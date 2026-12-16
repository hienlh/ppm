# ppm/341 stale usage reset fix

Branch: fix/ppm341-usage-stale-reset. Source tip: 9cc5d00ecad243c28628adc120ce1b8704e09f96, based on release 49d988da8. Retains unchanged ppm/327 predecessor 8d746601e (rebased copy of 5ea400f50). No merge, push, install, database or credential access.

## 1. Frozen reset countdown

Confirmed code defect in src/web/components/settings/accounts/account-usage-format.ts, formatResetTime: it prefers saved resetsInMinutes/resetsInHours over the absolute resetsAt. Those relative values are calculated by the Rust producer at the last successful sample and stored with the sample. An old relative value therefore stays unchanged across later renders, even after resetsAt has passed. This is not a three-minute clamp: it is a frozen relative snapshot.

AccountBucketRow passes this formatter to AccountUsageBar, which displays the saved percentage with the reset label. Implemented: prefer valid absolute resetsAt, update the displayed countdown as time passes, and show that the reset time has passed and a new reading is awaited. Retain the old percentage only as a clearly stale last-known value; do not assume that usage actually reset.

No stored account data was opened, so Alex's exact stored resetsAt has not been independently checked.

## 2. What Alex's 429 establishes

The sanitized live ppm.log lines for account id 99e94ac9 show Usage API 429 with a 3600-second cooldown at 02:02:45, 03:04:28, 04:07:46, 05:09:31, 06:11:12 and 07:12:56 UTC on 16 December. A 03:21:29 entry reports 2579 seconds. The same log also contains a successful usage read at 01:57:36 UTC, later than the reported last-good time of 15 December 18:24 UTC. The account card's timestamp versus that later log success needs follow-up; it must not be assumed that no read succeeded after 18:24.

In claude_usage.rs, fetch_account_at always first requests GET /api/oauth/usage. A 429 there immediately records cooldown and returns an error. Only a 403 explicitly describing a missing scope invokes the one-token Haiku POST /v1/messages fallback. Thus Alex's literal Usage API 429 log identifies the usage endpoint, not the Haiku request. Token lifetime does not itself select the fallback; missing scope does.

That usage-endpoint 429 establishes a rejected/rate-limited usage read and a Retry-After delay. It does NOT establish that Alex still has 100% weekly utilization or that the weekly reset failed. Those figures remain the previous sample. No raw response body or fresh quota headers were retained in this log, so the precise provider-side cause cannot be recovered from it.

For the Haiku fallback, existing code accepts available unified 5-hour/7-day utilization/reset headers even on 429, providing a fresh quota sample. With no such headers it emits Usage via message 429 and a cooldown; that alone cannot distinguish subscription exhaustion from request throttling. A fresh utilization header at/above 1 can identify the reported exhausted window, but a generic rate_limit_error or Retry-After alone is insufficient. Provider error codes can identify some spend-limit cases; use an explicit allowlist and sanitized labels rather than logging raw response bodies or guessing from a generic 429.

Official API documentation confirms that 429 can cover rate limits or spend caps, and that the error code is needed to distinguish a spend cap. These public API docs do not by themselves document every private OAuth usage-endpoint or subscription unified-header behavior:
- https://platform.claude.com/docs/en/api/errors
- https://platform.claude.com/docs/en/api/rate-limits

Implemented UI distinction: cooldown carries usage_endpoint or message_probe. Only endpoint throttling gets the quota-neutral explanation; a rejected message probe says it may be the account's real usage limit. Unknown source stays neutral. Never relabel an old 100% sample as confirmed current exhaustion.

## 3. One early manual retry after reset

Previously sample_with_min_age checked the per-account cooldown before reading stored usage, so Refresh could not make an early attempt after an elapsed reset. refresh_usage uses the same path with a 30-second minimum sample age; background sample uses zero.

Implemented: manual Refresh may consume one early attempt for a specific expired reset that is newer than the last successful sample. Serialize the eligibility check and consumption under the existing account sample lock; persist the consumed reset identity so repeated clicks or process restart cannot repeatedly bypass cooldown. Background polling must retain its backoff. If the early attempt returns 429, respect the new Retry-After and explain the result. A provider may still reject an early retry; passage of the saved reset is not proof that the endpoint is ready.

## Validation

- 55 unique Rust tests passed: 27 focused usage/recovery/reset tests plus 28 provider_lint tests. One integration test ran under two filters and is counted once.
- Clippy passed with existing baseline allowances for invisible_characters and never_loop (2m04s).
- Plain cargo build -p ppm-server passed (6m12s).
- Web tests: 20 passed, 0 failed, 80 assertions across usage-stale-reset, accounts-refresh-button and account-usage-caps.
- Web build passed; archive created with COPYFILE_DISABLE=1.
- Windows release-fast build from 9cc5d00ec passed (13m09s); both artifacts transferred with resumable SFTP and independently SHA256-verified on Windows.

Regressions cover absolute versus saved relative reset time, elapsed/future resets, persisted single manual retry across reopen, background polling remaining in cooldown, endpoint and message-probe source classification, and both card explanations. No real-browser entry test claimed.

## Artifacts

Built source: 9cc5d00ecad243c28628adc120ce1b8704e09f96. Both local hashes match the Mac outputs.

- Exe: D:/ppm-wt/ppm341-artifact/ppm-server.exe (185082791 bytes).
  SHA256: c2f13bb50d35cba61a1b313b439b5075010ce0197c1a270968b260ff915496ea
- Web: D:/ppm-wt/ppm341-artifact/ppm341-web.tar.gz (28690842 bytes, dist/web).
  SHA256: 6fa45b23545c1497e9ee6ebdd203e15848939293b838b7490f372f78d72c347e
## Remaining

Manager handles merge and install. Optional shared-clock and Assistant-status nits deferred. The exact provider-side reason for Alex's historical endpoint 429 cannot be recovered from the sanitized log alone.