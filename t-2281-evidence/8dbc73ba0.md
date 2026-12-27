PR #5978: Classify network timeouts, TLS failures, and HTTP refusals

Resolves #5927

Classifies model-call timeouts and TLS failures separately from other connection failures. Hub WebSocket transport errors now retain timeout, TLS, and HTTP tunnel or upgrade refusal codes. Keeps retry behavior for the new model-call codes and updates the error documentation. No new public error code: the callback deadline keeps reporting timeout.

## RULING-5927-1 compliance

The eleven reworked reviewer cases script transport timeouts again (Timeout code, one retry then a timeout escalation). The callback-deadline case scripts Timeout with should_retry Some(false) and escalates with one request. docs/permissions.md keeps the timeout parenthetical and timeout row; line 677 reads a timeout (no verdict-deadline case exists in production).

No pre-existing code's retry behaviour changes. Transport timeouts and TLS failures retry where connection_failed did, including one reviewer retry; http_error remains unretried. The callback deadline (Timeout with should_retry false) is not retried.

Timeout-source audit: the only Timeout producers reaching reviewer_retry are transport timeouts (net transport timeouts); no production path mints a reviewer verdict-deadline Timeout (reviewer.rs:509-539 handles only provider Failed/Cancelled, retry.rs:331 and reviewer.rs:1247 and cancel.rs:205 return non-Failure signals). The single should_retry false is the scripted callback-deadline test.

Recorded rulings: https://github.com/aakshintala/fiber/issues/5927#issuecomment-7627324897 https://github.com/aakshintala/fiber/issues/5927#issuecomment-7628647508 https://github.com/aakshintala/fiber/issues/5927#issuecomment-7630404725 https://github.com/aakshintala/fiber/issues/5927#issuecomment-7631677540
Local gate: pass at 2d74d91648ac40cbcb5556e8dfea2671c8c48b24 (CARGO_BUILD_JOBS=3 NEXTEST_TEST_THREADS=3 CARGO_INCREMENTAL=0 scripts/check --rules-by-path)


## Commit message
Classify network timeouts, TLS failures, and HTTP refusals (#5978)

Resolves #5927

Classifies model-call timeouts and TLS failures separately from other
connection failures. Hub WebSocket transport errors now retain timeout,
TLS, and HTTP tunnel or upgrade refusal codes. Keeps retry behavior for
the new model-call codes and updates the error documentation. No new
public error code: the callback deadline keeps reporting timeout.

## RULING-5927-1 compliance

The eleven reworked reviewer cases script transport timeouts again
(Timeout code, one retry then a timeout escalation). The
callback-deadline case scripts Timeout with should_retry Some(false) and
escalates with one request. docs/permissions.md keeps the timeout
parenthetical and timeout row; line 677 reads a timeout (no
verdict-deadline case exists in production).

No pre-existing code's retry behaviour changes. Transport timeouts and
TLS failures retry where connection_failed did, including one reviewer
retry; http_error remains unretried. The callback deadline (Timeout with
should_retry false) is not retried.

Timeout-source audit: the only Timeout producers reaching reviewer_retry
are transport timeouts (net transport timeouts); no production path
mints a reviewer verdict-deadline Timeout (reviewer.rs:509-539 handles
only provider Failed/Cancelled, retry.rs:331 and reviewer.rs:1247 and
cancel.rs:205 return non-Failure signals). The single should_retry false
is the scripted callback-deadline test.

Recorded rulings:
https://github.com/aakshintala/fiber/issues/5927#issuecomment-7627324897
https://github.com/aakshintala/fiber/issues/5927#issuecomment-7628647508
https://github.com/aakshintala/fiber/issues/5927#issuecomment-7630404725
https://github.com/aakshintala/fiber/issues/5927#issuecomment-7631677540
Local gate: pass at 2d74d91648ac40cbcb5556e8dfea2671c8c48b24
(CARGO_BUILD_JOBS=3 NEXTEST_TEST_THREADS=3 CARGO_INCREMENTAL=0
scripts/check --rules-by-path)

---------

Co-authored-by: Claude Sonnet 5.5 <noreply@anthropic.com>

## Issue #5927: net: give TLS, timeout and HTTP status errors their own codes before 1.0 fixes the error codes
## Problem

`net` maps every transport error to `ConnectionFailed` (`crates/net/src/lib.rs:290-303`; #4270 audit, finding 12, split out of #5459). A person or a script can't tell a TLS failure from a timeout or an HTTP status. Error codes are part of what 1.0 promises (`docs/releasing.md`, "Versions"). Splitting `ConnectionFailed` after 1.0 would break any script that matches on it, so this lands before the tag.

## Change

Give TLS failures, timeouts and HTTP status errors their own codes wherever a caller reports them. Add the codes to `docs/errors.md`. `ConnectionFailed` keeps only what is left: refused, reset and DNS. #5459 keeps the move of feature logic out of `main`, which has no behaviour change and comes after 1.0 (v1.1).

Written against c3d608f22bb5

