# Review context: RULING-5390-2

This is an evidence extract, not a new ruling. Source: https://github.com/aakshintala/fiber/issues/5390#issuecomment-7369594041.

RULING-5390-2 states: “The production callers that run a child through `.output()` with no bound and that the review named. On main those are `crates/worktree/src/{project.rs:41, create.rs:221/229, lib.rs:288/297/313}`, `crates/tools/src/shell/sandbox/protected/baseline.rs:36/157` and `crates/tui/src/files.rs:316`. Each one swaps `.output()` for the helper, with errors carried exactly as before.” It further limits swaps to mechanical conversions, and excludes non-Git callers unless named.

refutes: The P3 assertion that there is no ruling authorizing `crates/tools/src/shell/sandbox/protected/baseline.rs`, `crates/tui/src/files.rs`, `crates/worktree/src/create.rs`, and `crates/worktree/src/lib.rs`. All four paths are explicitly named in RULING-5390-2. The current diff is mechanical and retains caller error mappings. `crates/doors/src/notes.rs` is absent from the current diff.

Independent second opinion and detailed path-by-path evidence: `run/fiber-5390-second-opinion-ruling-result.md` (outside checkout).
