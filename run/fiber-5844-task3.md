# Task 3 regression proof

The paging-residency tests pass with compression enabled and detect regressions in each stored-content path.

## Gate

`cargo nextest list -p tui -E 'test(context_view::tests::paging_residency_)'` listed both tests in `run/fiber-5844-task3-list.log`.

`cargo nextest run -p tui -E 'test(context_view::tests::paging_residency_)'` passed both tests after formatting. The durable output is `run/fiber-5844-task3-final.log`; its summary is `2 tests run: 2 passed, 9319 skipped`.

The tests replay scale-1 paging events and enforce the one-third resident-content limit. They also check that `Largest` stores metadata only. A fixed JSON fixture pins the `slot_value` bytes for text, image, and empty content. The same fixture passes when content uses the plain fallback.

## Negative controls

Each scratch change preserved the new storage types so the regression tests compiled against the altered behavior. No scratch changes were applied to the lane worktree.

- Returning `Plain(content)` instead of compressing caused both tests to fail at their compressed-storage assertions. See `run/fiber-5844-task3-uncompressed.log`; both tests failed with `nonempty result content is stored compressed`.
- Re-adding a cloned content vector to `Largest` caused the paging test to fail the metadata-size assertion. See `run/fiber-5844-task3-duplicate-largest.log`; it reported `left: 104` and `right: 80`.
- Removing the empty-content marker caused the slot test to fail. See `run/fiber-5844-task3-empty-marker.log`; resident bytes were `Some(10)` instead of `Some(0)`.
- Making the plain fallback decoder return empty content caused the fixed slot fixture to fail. See `run/fiber-5844-task3-plain-fallback.log`; the assertion reported `plain fallback content keeps the slot bytes unchanged`.

The selector output is in `run/fiber-5844-task3-list.log`. The first green run, before formatting, is in `run/fiber-5844-task3-green.log`.
