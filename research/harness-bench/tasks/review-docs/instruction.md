Fiber ticket #6485: update the workflow and CI docs: pull requests open ready after review, not as drafts. Drafts select the same jobs except mutation testing, which runs on a draft only for a yard/ branch or the mutants label. Marking ready reruns the selection and can reuse a same-head mutants pass. Preserve the rest of the merge rules. Edit docs/ci.md and docs/workflow.md.

Work in /app. Run `eval-check` to check your work; it prints a single pass or fail line. The final verdict uses separate tests.
