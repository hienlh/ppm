# ppm/327 usage review fixes

Base: release commit 8f239d8ef. Branch: fix/ppm327-review-fixes.

## Changes

- Usage 401 recovery now calls refresh_if_current with the rejected token, then reads the current stored token for its single retry. A concurrent chat refresh is reused rather than rotated again.
- A guarded refresh reporting Account unavailable records an account_unavailable skip; it does not request another sign-in.
- Non-OAuth accounts return without recording a usage error and clear any previous read error, preserving the neutral API-key usage card.

## Validation

Mac native gate completed with exit 0 on 16 December 2026, using CARGO_BUILD_JOBS=4, RUST_MIN_STACK=16777216 and the task-owned target directory.

- 8 usage recovery tests passed, including three new regressions: chat and poller reject the same token, account parked while usage 401 is in flight, and API-key account has no usage error/provider request.
- 17 claude_usage tests and 1 refresh_gap test passed.
- 28 provider_lint tests passed. Total: 54 passing tests, zero failures.
- Clippy passed in 2m34s with the existing invisible_characters/never_loop allowances; repository warnings remain (588 reported).
- Plain cargo build -p ppm-server passed in 3m52s; repository warnings remain (35 reported).
- git diff --check passed.

Mac logs: /tmp/ppm327-review-test.log, /tmp/ppm327-review-clippy.log, /tmp/ppm327-review-build.log. Local test log: D:/ppm-wt/ppm327-review-test.log.

No Windows build, merge, push, install or live database access. Claude cross-review is arranged by QL. The ppm/339 status/switch hold integration and review nits remain outside this change.

Unresolved questions: none within the assigned scope.
