Fiber ticket #6504: find the stale claim that issue #3652 tracks the 15 ms per MiB fold target. Correct it: the target was dropped after #5914 measured under 9% savings from caching row counts. Preserve the 138 ms ceiling and other measurements. Edit docs/tui.md only.

Work in /app. Run `eval-check` to check your work; it prints a single pass or fail line. The final verdict uses separate tests.
