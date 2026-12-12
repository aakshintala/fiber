# Fiber product page prototype

A static, dark product page for #2926. Open `index.html` in a browser.
There is no build step. The page makes no third-party requests. Fonts come
from the system. The Docs link opens the rendered guide on the site; the other links to the docs and source open GitHub when followed.

The page stays readable with JavaScript off. JavaScript only copies the
install command. If clipboard access fails, it selects the command for
manual copying.

## Files

- `index.html`: the pitch, install command, screenshot, screen guide, budgets and differentiators
- `style.css`: the dark layout, system serif heading and responsive labels
- `site.js`: copy button and clipboard fallback
- `fiber-logo.png`: the TUI's image logo, 640 × 160: `crates/tui/assets/logo-mask.bin` tinted as `research/tui-prototype/src/logo.rs` tints it (the wave in accent, each letter its step of the dark theme's gradient, `docs/tui.md`, "The logo")
- `fiber-tui.png`: the real TUI's frame, 2240 × 1344 pixels, drawn from a tmux capture of the release binary ("Screenshot source")
- `README.md`: opening instructions, screenshot provenance and content sources

The screenshot is about 290 KiB and flat colour, so the page serves it
at its own size. It displays at up to 1280 px wide, wider than the 860 px
text column. It is not a link. The 4 labels use percentage positions over
blank cells of the screenshot. At 900 px and below they become a short
list under the image, because a label's pixel size is fixed while the image
shrinks, and the narrower overlays would cover text.

## Screenshot source

The screenshot is the shipped `fiber` release binary's own output at 160 × 48
cells, in the default dark theme. `research/site-screenshot/capture.sh` runs
the binary in a tmux pane and reads the pane with `tmux capture-pane -e -p`.
`research/site-screenshot/render.py` draws that text as the PNG. The cells,
colours and stripes are the binary's; the pixels are drawn by `render.py`
in DejaVu Sans Mono, not by Ghostty.

The capture ran under tmux with Ghostty's detection variables
(`TERM=xterm-ghostty`, `TERM_PROGRAM=ghostty`, `COLORTERM=truecolor`, and
`TMUX` and `STY` unset in the binary's environment). `docs/tui.md`, "Look",
draws the ▌ stripes only in Ghostty, WezTerm and kitty and not inside tmux,
so a plain tmux capture would leave them out. tmux is only the parser here:
the binary believes it is on Ghostty. Image protocols do not reach tmux, so
no image logo is in the frame, and a session view draws none anyway.

The session is scripted. Each of three throwaway workspaces, `fiber`,
`pi-rig` and `beacon`, runs the built-in `scripted` provider
(`docs/model-routing.md`, "The scripted provider"): the model chip reads
`scripted/s.json`, and there is no quota, so the panel shows no Quota card.
Names, branches and paths are made up. The shown session is `fiber`'s: five
edits, a reviewer delegate that stays running, a background job, then a
finished turn with a table. A second prompt makes two `cargo mutants` calls,
which a standing rule asks about. The `pi-rig` session waits on its own
approval and `beacon` has finished a turn. The capture opens `pi-rig`'s
session and comes back, so its request joins this session's in the shared
queue (`docs/tui.md`, "Approvals and questions"), which is what makes it
"Approval 1 of 2". The panel's working directory shows the shown
workspace's full path as the panel draws it: the fixed, made-up
`/tmp/demo/work/fiber`. The model chip reads `scripted/s.json` because a
scripted model's id is its script's path (`docs/model-routing.md`, "The
scripted provider"); no script field renames it. A script's `usage` sets the
token counts but not the cost, so the panel's cost reads `unknown`.

To retake it, on Linux with `tmux`, `git`, `timeout` (coreutils) and
`python3`, plus `librsvg2-2`, `libcairo2` and `fonts-dejavu-mono` (the
renderer loads their Linux `.so` names; it installs nothing), from the
repository root. macOS is not supported: it has no `timeout`, and the
renderer's library names are Linux's. `/tmp/demo` must not exist:

```sh
cargo build --release -p main
bash research/site-screenshot/capture.sh "$TMPDIR/shot"
python3 -I research/site-screenshot/render.py "$TMPDIR/shot/frame.ansi" "$TMPDIR/shot/fiber-tui.png"
```

`capture.sh` makes its own root at the fixed path `/tmp/demo`, with the shown
workspace at `/tmp/demo/work/fiber`, `HOME`, `FIBER_HOME` and the git identity
pinned to it, a private tmux socket, and a stop of everything it started. It
creates `/tmp/demo` with `mkdir`, refuses to run when that path already exists
so it never overwrites or removes data it did not make, and removes the root
at the end. It takes about 15 seconds. Its waits poll the pane's text and fail
with the last frame at a bound. Measured: the first frame 0.3 s against 30 s,
the finished turn 0.5 s against 60 s, and the settle 10.8 s against 40 s. The
settle waits until every waiting card's age reads 11 s, past its 10-second
pulse (`docs/tui.md`, "State glyphs"), and two reads agree. It exits non-zero
unless the frame holds 24-bit colour, the stripe, `Approval 1 of 2`,
`NEEDS INPUT`, `Changed files`, `Delegates`, `Jobs`, and none of the real
user name, host name, home path, `/srv`, `/home` or `/Users`.

`render.py` draws each cell 14 × 28 px with DejaVu Sans Mono sized to a 14 px
advance. The default foreground is (229, 229, 229) and the default background
(0, 0, 0), distinct from the `panel` (12, 12, 17) and `surface` (26, 26, 34)
tints. Block elements are filled rectangles, as a terminal draws them.

The scene, size, theme and procedure are fixed. Elapsed times, the spinner
frame, session ids and the rail's order of
projects differ from run to run, so the PNG is not compared byte for byte.
The committed image was drawn from the binary built at `a5b5af1e7`. The page
is not a claim that every part of the scene is final; the rail and home match
`docs/tui.md` at that commit, and `rail_look.rs` and `home_rail.rs` pass there.

## Content sources

Figures and claims were checked against this branch's docs at
`60e174c26086c6836750add05015dab976b29159`. The page links to the
corresponding sections on main for readers.

- Pitch: `docs/invocation.md`, "Two doors" and "The hub"; `docs/delegates.md`,
  "Harnesses"; `docs/extensions.md`, "What an extension is".
- Install command and supported systems: `docs/releasing.md`, “Installing”
  and “What a release publishes”. The command is reproduced from the doc. This task did
  not verify a published release or execute the installer.
- Budgets: `docs/performance.md`, "Budgets". The page quotes four
  ceilings, all gated on Linux x86_64: idle headless session 13,312 KiB
  peak RSS, terminal to its first frame for a new session 50 ms, session
  start 20 ms, and zero context switches in the idle window.
- Hub and clients: `docs/invocation.md`, "The hub" and "Remote clients".
- Extensions: `docs/extensions.md`, "What an extension is" (same seams,
  replacing a built-in by name, Lua at about 120 to 150 KiB, process
  extensions) and "Commands and screens".
- Delegates: `docs/delegates.md`, "What a delegate is" and "Harnesses".
- Reviewer: `docs/permissions.md`, "The reviewer" and "What happens on a
  block".
- Import: `docs/configuration.md`, "Importing".
- Providers: `docs/model-routing.md`, “Protocols and providers”. The doc
  calls these eleven first-party providers, grouping OpenCode's two
  packages in one row. “Keys, tokens and OAuth” names ChatGPT/codex as
  the shipped subscription login.

## Scope

This is the owner's single approved direction, kept on `site/vision`.
The screenshot is the real TUI's frame, not recreated HTML terminal cells.
Nothing has been published.

## Verification

The label check ran on the committed frame's cell grid: for every terminal
width from 837 px to 1280 px in 1 px steps, with 11 px labels and a
character width of 0.55 and 0.62 em, every cell under a label box or its
stem is a space, and no two labels overlap. At 1280, 1000 and 837 px the
boxes sit on rows 28 to 31 (rail), 16 to 18 (conversation), 40 to 42 (panel)
and 43 to 46 (approval). Moving a label onto text makes the check fail. The
labels become a list at 900 px and below, so no narrower overlay is checked.
The panel's stem hangs from the right end of its label and the approval's
rises from the top of its label, so neither lands on the approval panel's
edges. No browser was available, so no render of the page was inspected, and
true phone width still needs a device check before this ships.
