# ppm/327: urgent Claude usage hotfix

Branch: `fix/ppm327-usage-hotfix`, rebased cleanly onto `f9133951680684a005e8b7aeae3dadcb028ae4a0` (original base `0d0c6eda2693a2714c5bd4a9d071a01382960a83`).

## Problem and change

The Rust backup-import path saved accounts but never requested usage. Temporary imports also bypassed token refresh. Token-add and OAuth completion already requested usage. Import now queues a background read for every enabled account it saved, with the existing one-second stagger; a failed reading does not undo the import. Completion broadcasts an Accounts change so open cards reload. Each read is bounded by the existing HTTP timeouts.

TS provenance: `c9bcd6ad2` added `refreshUsageForAccount` after manual add/OAuth and `if (result.imported > 0) void refreshUsageNow()` after backup import, in `src/server/routes/accounts.ts`. The Accounts pane's global refresh button is in `accounts-pane-header.tsx` (introduced by `f147a0cfc`, subsequently styled in `22fa464c5`). Rust already had global refresh; this patch adds the requested per-account action and retains the shared usage sampler.

Usage cooldowns previously used the first 20 characters of a token in both TS and Rust. The patch uses account ids, with explicit sharing only when saved profile account UUIDs match. Labels, email and organization alone never prove sameness. Cards show existing non-secret email/org metadata, duplicate-account labels, and remaining usage cooldown. Transient profile-fetch failures retain the previous profile metadata. No credentials were inspected or compared for the incident.

A reading requires OAuth scope, not a particular token lifetime. A profile-scoped temporary token can read `/api/oauth/usage`. A scope-refused token uses the existing one-token Haiku request and its rate-limit headers, including headers on a 429. That fallback costs a tiny amount of inference quota and is disclosed on the card/action. If neither path yields usage, the account remains unknown. Under lowest-usage, selection prefers known accounts with room, then unknown OAuth accounts, then known accounts without room but under their user cap. Round-robin keeps its previous rotation, including unknown OAuth and API-key accounts. API keys are not classified as unknown. Every path retains normal status, authentication, park and cap checks.

## Assistant and API

- Existing `settings_get` exposes `accounts.claude.<id>.usage_status`: read-only, including last error and unknown-usage policy.
- New `settings_run` action `claude_usage_refresh`, argument `accountId`: direct protection (no mandatory card in Full mode; normal Ask-mode approval applies). Calls `POST /api/accounts/<id>/usage/refresh`.
- Refresh respects provider cooldown, serializes per-account reads, and reuses a successful reading for 30 seconds to prevent repeated tiny inference probes.
- This hotfix does not change a chat binding or send a turn. The Initializing/retry/status changes remain on `fix/ppm327-cap-switch` for follow-up.

## Validation

Windows account-card tests: 13 pass, 60 assertions. Full TypeScript check and web production build passed. Final reviewed Rust run: 24 targeted tests and 28 provider-lint tests passed; clippy passed with the documented baseline allowances; plain non-test cargo build passed. Windows release-fast cross-build passed on the Mac. Windows headless desktop and phone entry checks passed against the actual executable, including refresh POST, safe identity/duplicate display, error/unknown state and 28/26px button heights. First phone attempt was blocked by the guided tour; corrected the fixture to seed a complete dismissed-onboarding state, then both viewports passed in 3.3 seconds. Rust runs only on the Mac; Windows browser check uses a scratch HOME and PPM_RS_HOME under D:, fake account data, and a dead outbound proxy. No install, merge or push.

Plain clippy on the base has three existing errors (`invisible_characters` in chat/socket.rs and two `never_loop` errors in cli/lifecycle.rs). Targeted lint runs allow those two known lint categories; other diagnostics remain enabled.

Rebase verification: all four hotfix commits are unchanged according to `git range-diff`; rebased sequence ends at `2ac7bfd64`. Comparing that tree with validated `86c1aa12c`, differences are only the nine upstream ppm/325 test/report files. The full tree excluding `tests/**` and `plans/reports/**` is identical. No rebuild is needed for this rebase; the executable and web assets below still correspond to the same production source.

## Artifact and review

- Executable code commit: `4a72c31a6c051bedf02db1ceca18fd7c246a61ae`; subsequent commit changes only the test fixture and this report.
- Windows executable: `D:/ppm-wt/ppm327-usage-artifact/ppm-server.exe`.
- SHA256: `401a8deb4c2f826cd09323ba0278f66b919aa45c40f2e67bed828edd5e39e5ea` (Mac and Windows agree).
- Web assets: `D:/ppm-wt/ppm327-usage-hotfix/dist/web`.
- Entry-check scratch: `D:/ppm-wt/ppm327-usage-entry-2`; exact server child and headless browser closed by harness.
- Claude Opus review: findings closed through `4a72c31a6`; no remaining blockers.
- Mac logs: `/tmp/ppm327-usage-test.log`, `/tmp/ppm327-usage-provider-lint.log`, `/tmp/ppm327-usage-clippy.log`, `/tmp/ppm327-usage-build.log`, `/tmp/ppm327-usage-winbuild.log`.

## Limits and follow-up

The actual new Alex token scope and whether the two entries belong to one provider account cannot be established from the permitted operational logs. Existing successful-poll logs did not name account ids. This patch logs account id and success/failure without credentials.

Claude has no per-project account allowlist. Nxsys business-only remains manager policy. Follow-up proposal: project `claudeAccountIds` setting, enforced by selection and explicit switching, exposed through a scoped Assistant settings tool with approval when widening access. Not implemented here.
