# A much smaller test set for the agent loop

The question: if `crates/loop` had about one line of test per line of product
code, which faults would the tests stop catching?

This directory holds the fixed candidate set. It does not yet answer the
question: no breaking edit (`cargo mutants`) has been run on either set, and no
past bug has been taken back out. The set was fixed first so that no result
could shape it, and it does not change once measuring starts.

Base commit: `9584cbfc0e054c56d2a74dab78918cb037e532b4`. Nothing under
`crates/` changes: the set is `kept-tests.txt`, the list of kept tests, and
`cut.py`, which rebuilds the set from the base commit. The git tree hash of the
rebuilt `crates/loop` is `18844d949c96bcb2630ffe3a3a4bfef3a6dd750e`.

## Counts

| Lines, `crates/loop` | Base | Smaller set |
| --- | ---: | ---: |
| Product | 25,961 | 25,961 |
| Unit tests | 85,465 | 5,763 |
| Integration tests | 74,369 | 17,453 |
| Shared test helpers and jigs | 6,142 | 2,020 |
| All test code | 165,976 | 25,236 |
| Test lines per product line | 6.39 | 0.97 |

The base has 3,579 `#[test]` functions (2,369 under `src/`, 1,210 under
`tests/`). The smaller set has 255 (64 and 191), and all of them pass.

## Counting method

`count.py` counts both trees the same way. A line counts when it holds anything
but whitespace outside a comment, so blank lines, comment lines and doc comments
are left out. Test lines are:

- every `.rs` file under `tests/` and `examples/` (the jigs);
- under `src/`, every `tests.rs`, `*_tests.rs` and `test_world.rs`;
- in any other `src/` file, what `#[cfg(test)]` gates: inline test modules and
  the hooks tests use.

Product lines are the other lines under `src/`. Not counted on either side: data
files (test fixtures, `proptest-regressions`, `prompt/`), and helpers in other
crates such as `fakes-contract`.

## The keep-or-drop rule

It names no file of this crate, so it can be used on another one.

1. Set the cap first: test lines, helpers included, at most the product lines.
2. Drop tests of test tooling (jigs, evaluation harnesses) with their helpers.
3. Keep a test only when it shows something a user or a calling crate can see:
   a command's answer, what is written to the log, what a model or reviewer is
   sent, what runs or is refused, an exit status.
4. Spend the most on what is dangerous to get wrong: permissions and the command
   reviewer, saved sessions and resume, crashes and cancelling. There, keep one
   test for each distinct way of failing (deny, allow, ask, fail closed; each
   kind of interrupted log).
5. Elsewhere keep one main-path test for a feature, or none when the feature is
   minor and its failure would be seen at once and lose nothing.
6. Where two tests show the same behaviour, keep the one through the public API.
   Keep a unit test where no public-API test shows the behaviour, or where the
   rule is a security decision table.
7. Drop variants of one rule: boundary values, output shapes, wording of
   messages and prompts, internal bookkeeping, timing records.
8. If the count is over the cap, drop from step 5 first, starting with the files
   whose fixtures cost the most lines per test kept.
9. Fix the list before any mutant or past-bug result exists, and do not change it
   after.

## How this set was chosen

- Tests were judged from their names, their file and what that file covers, not
  by reading every body. A name that misdescribes its test would be misjudged.
- `kept-tests.txt` lists every kept test by file. Every other test is dropped.
- No test was merged or rewritten.
- The first list came to 1.10 lines per product line. Tests were then dropped
  under step 8 until it came to 0.99. No breaking edit or past bug had been run.
  `cut.py` then removed more unused helpers, which gives 0.97; the list of kept
  tests did not change.
- Some areas keep no integration test, among them notes, naming, warming, quota
  notices, server prompts, skills sent again, late extensions, reload, status
  and tool search. A few of these keep a unit test.

## Repeating it

Rebuild the set in a throwaway copy of the base, count it and run it (run from
the repository root):

```sh
base=9584cbfc0e054c56d2a74dab78918cb037e532b4
notes=$PWD/research/loop-test-cut
tree=$(mktemp -d)
git archive "$base" | tar -x -C "$tree"
git -C "$tree" init -q
git -C "$tree" add -A
git -C "$tree" commit -qm base
python3 -I "$notes/cut.py" "$tree" "$notes/kept-tests.txt"
python3 -I "$notes/count.py" "$tree/crates/loop"
(cd "$tree" && cargo nextest run -p loop)
```

`cut.py` removes the unlisted tests, then the helpers the compiler reports as
unused. It prints the tree hash of the rebuilt `crates/loop` and exits non-zero
when it is not the one above.

The cut tree still compiles with some unused-code warnings, such as unused
fields, variants, imports and macros. Clippy was not run on it: it is never
merged.
