# Terminal tests outside app: duplicate audit (partial)

Commit read: `eccd10e696f511a09e97e95e97e1f3cba1d0f95e`.

This is an incomplete audit, not a deletion list. The descriptions of t-2364,
t-2365 and t-2366, including their area boundaries and tests they say to leave,
were not available in the checkout; this job has no GitHub sign-in. In
particular, do not interpret an empty section as evidence that its area has no
duplicates. Obtain those tickets and check their exclusions and bug-fix history
before proposing any deletion. No candidate is listed without a read of both
tests and a fault-for-fault argument.

## t-2364

No verified deletion candidates. The ticket's area and leave-in-place list are
unread, so the tests examined below cannot safely be assigned to this ticket.

## t-2365

No verified deletion candidates. The ticket's area and leave-in-place list are
unread, so the tests examined below cannot safely be assigned to this ticket.

## t-2366

No verified deletion candidates. The ticket's area and leave-in-place list are
unread, so the tests examined below cannot safely be assigned to this ticket.
A local reference to issue #2366 in `research/decision-models/README.md` concerns
a reviewer prompt, not terminal test deletion; it does not establish this
section's scope.

## Reading and next steps

Fully read `crates/tui/src/clipboard_tests.rs` and
`crates/tui/src/appearance_tests.rs`. The clipboard tests cover OSC 52 framing,
clipboard command selection, SSH suppression and PATH lookup; they do not
provide an obvious same-fault match for the appearance tests, which cover theme
reports, OSC 11 parsing and colour scaling. Within appearance tests,
`scale_takes_one_to_four_hex_digits` and `osc_11_replies` both exercise valid
colour lengths, but the former also asserts invalid inputs and exact scale
results; the latter exercises complete replies, terminators, consumption and
appearance. Neither is established as wholly redundant by the other.

`crates/tui/src/attention_tests.rs`, `crates/tui/src/working_tests.rs`, and
`crates/tui/src/copy_tests.rs` were inspected only in part; they remain unread
for this audit. All other test-bearing files under `crates/tui` outside
`src/app/`, including inline tests, integration tests and their associated
snapshots, are unread. Files with app tests directly under `src/` are also
unread. The two fully read files have not been compared against the rest of
the crate or checked against the deletion tickets' exclusions and bug-fix
history.

Resume by obtaining the three ticket bodies, partitioning the unread files by
their actual scopes, and reading potential candidate and kept tests together in
small pieces. For each candidate, record every assertion and input and explain
which kept test fails for each corresponding fault, including wiring and edge
cases. Keep any test whose unique coverage or required exclusion cannot be
ruled out.
