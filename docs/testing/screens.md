# Testing screens

How a terminal UI screen is tested. It is part of `docs/testing.md`.
Which behaviour a screen test checks, and at which level, is `docs/testing.md`, "What a test is for".

## Screens


The terminal UI is tested by feeding a sequence of events to its drawing code
and comparing the whole in-memory screen (ratatui's `TestBackend`) against a
stored snapshot. CI never writes a snapshot: a changed screen fails and shows
the difference, and an accepted change appears in the pull request.

Input is tested the same way: key presses are fed to the TUI's input handling,
and the test asserts the commands it sends to the session.

The `/feedback` overlay has a whole-screen `TestBackend` snapshot at 80 by
24. A second screen test checks a path and URL that wrap but fit, and checks
that `y` copies the complete original URL. Fallback coverage checks the full
attach instruction below the link. Input tests also cover Esc, the frame's
✕ and outside-click close.

A few tests run the real binary in a pseudo-terminal, for what memory cannot
show: raw mode, resize, the terminal restored on exit, and eight journeys that
cross features. The 80-by-24 test in `crates/main/tests/screens/overlay_scroll.rs`
runs an over-budget feedback report to its final attach instruction, checks the
scroll markers and fixed title and footer, then exits and checks the terminal
is restored. Two are in `crates/main/tests/screens/terminal.rs`: from a prompt
through an approval, a resize and a quit, and from a turn through a quit, a
resume and a new answer. Five are in `crates/main/tests/screens/journeys.rs`: an image
pasted, answered, closed and resumed; the model picker matched by display name,
switched and answered on the new model; a question form answered, then the
session's second form declined; and an interrupted turn followed by a turn
whose failed model call Fiber retries; and selecting a vendor-only model in
the picker and completing a turn with it. The journey in
`crates/main/tests/screens/inline_images.rs` scrolls and clicks an inline PNG, opens
the viewer, and asserts one transmit and place before a session-change delete,
with no later image writes. The 255-read journey past the placeholder range,
whose past-range caption click opens its viewer with no placeholder grid above
it, runs in `crates/main/tests/main_journeys.rs` after merge.

The journeys in `journeys.rs` snapshot the settled grid with `insta` at named
moments, as its text rows and cursor state. The cursor line holds the
coordinates when the cursor is visible and `cursor=hidden` otherwise, because a
hidden cursor's parked coordinate is not user-visible and varies between
identical frames. They never snapshot colour, which stays with the in-process
snapshots and the look tests. Their panel shows no cards, so no panel figure or
temp path reaches a snapshot. Before comparing, filters replace session ids,
clock times, the working line's spinner and elapsed time, closing-row
durations, tool-group spinner and duration, and provider-heading freshness
status, so no unfiltered live value reaches a snapshot. The snapshots live in
`crates/main/tests/screens/snapshots/`, and CI never writes one.

The binary-level tests in `crates/main/tests` that assert on the terminal
UI's screen use one driver, `crates/main/tests/support/pty.rs`. It feeds
the bytes it reads into a `vt100` parser, which rebuilds the screen as a
grid, and the test asserts on that grid: its text, its rows, each cell's
colours and attributes, the cursor position, and the alternate-screen and
hidden-cursor flags. Each wait is a predicate over the grid with one named
deadline; a wait the terminal ends before failing shows the last grid.
The driver takes a grid snapshot for a wait only when no synchronized
output block (mode 2026) is open, so a wait sees whole frames and never a
mix of the old frame and the new one; a stream without mode 2026 snapshots
after each read.

A test that compares two moments of one run replays the driver's captured output, cut at an offset, through a `vt100` parser of the driver's size; the replay is the driver's grid at that offset. Each cut ends where no synchronized output block is open, and every byte the replay feeds was drawn at the replay's size.

The terminal is 120 by 32 unless a test picks the size its layout needs
(the look tests use 160 by 48). The driver pins `TERM` to
`xterm-256color` and answers the binary's capability queries for a fixed
dark terminal.

`scripts/look-diff` compares one look test's final screen to a prototype
capture: it runs the named look test with a switch that dumps the output
through the last grid wait the test completes, replays the dump through the same `vt100`
parser into a grid, and compares the grid to the capture row by row with
trailing spaces trimmed, plus each cell's colours and attributes when
the `.ansi` capture is given. It prints one verdict line: `look: match
<test>`, `look: differs <test> rows=<n> cells=<m> diff=<path>`, or
`look: error <test> <reason>` for a missing capture, a failing test or
a size mismatch.

Bytes that never reach the cells, such as the window title, the OSC 9
desktop notification, a bell and the mode-enable sequences, are waited
for on the raw output instead. Such a wait searches from a `Mark` returned
by a match or a write, never from a length taken by hand; `wait_bytes_any`
is reserved for an intentional wait from the start of the stream. The Mark
keeps the byte boundary paired with its last complete frame, so two markers
can be matched from the same input boundary regardless of arrival order.

A screen predicate checks every cell property its assertions read, so a
partial redraw can't satisfy it. A needle that can be empty must `expect`,
never default: `contains("")` is unconditionally true, so the wait would
return on the first frame. A test sends input only after output the
terminal already emits once it is ready for that input, such as the
mode-enable sequences or the end of the first frame, never after a grid
match alone. That signal is existing output: the shipped binary gets no
test-only switch (`docs/testing.md`, "Levels"); whether a pointer target is ready is the session-event rule below, which binds only a row background data can still move

A test reads the grid outside a wait only when the frame is settled: the wait just before it checked every cell property the read asserts, with no input in between, or the test has seen the last output that can change those cells and the grid shows its effect. A text-only wait, a poll, a sleep or a raw-byte marker does not settle a frame. Each such read names its signal in a `// settled:` comment.

A test whose subject is the wait itself, such as the wait-floor test in `crates/main/tests/screens/pty_sync_output.rs`, may assert on the grid that wait returned. Its predicate has to accept more than one frame, a stale one and a fresh one, so the wait cannot check the property under test: which frame it returned is the assertion. That grid is the wait's own result, so the frame is settled, with no input since the wait returned. The read still carries a `// settled:` comment naming the wait, which is what exempts it from the ratchet below; the ratchet's wait-span exclusions are unchanged. The allowance covers only the returned grid, never a later read of the live screen, and it does not extend to a test of anything other than the wait.

The grid-read ratchet counts unmarked grid-read lines per file under `crates/main/tests/`, outside `crates/main/tests/support/`. A source line counts when it holds one of `.screen()`, `.cell(`, `.contents` or `.rows`: acquiring a grid, or reading its cells, text or rows — even inside a string literal or a block comment. A line whose trimmed start begins `//` never counts, and neither does a line inside a `wait_screen` call's span: the wait's own check settles the grid, so its predicate reads are the assertion rather than a read outside a wait. The same holds for a line inside a listed wait helper's call span: a name joins the list only when the helper passes its predicate argument to a `wait_screen` call, so the predicate lines at its call sites are the wait's own check too. `feed` in `look.rs` is the first such helper. The literal text `// settled:` on the read line or the line before it exempts the line, even inside a string literal: the count is a conservative upper bound, so over-counting a read inside a string, or exempting on marker text inside a string, never lets a real unsettled read slip past. A `.screen` field access without the call parens is not a call. Each file holds at most its inline maximum in `scripts/check`; a file missing from that table holds none, and each file's maximum is independent. The rule is deliberately outside-a-wait: a predicate that derives its expected value from the grid it asserts on sits inside the wait, where a line ratchet cannot tell it from the wait's own probe, so that shape stays outside this check. The count covers the lines that read a grid, not the assertions that use one: a helper's reads count once in the file that defines it, and a helper under `crates/main/tests/support/` counts nowhere, so a comparison of grids a helper already produced, such as `assert_eq!(screens[a], screens[b])`, adds nothing to any file's count. A `mouse <path> <maximum>` entry in the same table caps that file's mouse-event lines: a source line holding one of `[<0;`, `[<3;`, `[<32;` or `[<35;`, the SGR press, release, drag and motion reports, outside the frame-locked click helpers' call spans. A line whose trimmed start begins `//` never counts, wheel reports stay outside the count, and a file missing from the mouse entries holds none.

A pointer event targets a row whose position the test has made final with a
signal, not by matching rows drawn so far. A row that background data can
still move, such as the panel while usage folds in, is clicked only after
the test has seen the session event that carries the last such data, and
the grid shows that event's effect. Adding one more "this row is drawn"
condition to a wait is not a readiness signal.

A test that clicks, drags or hovers sends its reports through the driver's
frame-locked click helper (`Run::click_where` and `Run::mouse_where` in
`crates/main/tests/support/pty.rs`) instead of computing coordinates from
a grid it read earlier. The helper finds the target in the frame it is
about to act on, and writes only when the published grid still equals that
frame. When the frame changed between the find and the write, the helper
finds the target again under the call's one wait.

The driver reads the terminal on a thread from the first frame to end of
file, and takes the markers it waits for over a channel, as `watch` in
`crates/tui/src/pty_watch.rs` does. The pair comes from
`fakes::pty::open`. A reader that stops after a marker
lets the terminal's output queue fill, so the code under test blocks
writing a frame and the test hangs on a wait it caused itself. On quit
the driver reaps the binary, then reads to end of file, so every byte
written before the exit is read.
