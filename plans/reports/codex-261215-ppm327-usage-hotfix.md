# ppm/327: urgent Claude usage hotfix

Branch: `fix/ppm327-usage-hotfix`, based on `0d0c6eda2693a2714c5bd4a9d071a01382960a83`.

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

Windows account-card tests: 13 pass, 60 assertions. Full TypeScript check and web production build passed. Final reviewed Rust run and Windows artifact pending. Rust runs only on the Mac; Windows browser check uses a scratch HOME and PPM_RS_HOME under D:, fake account data, and a dead outbound proxy. No install, merge or push.

Plain clippy on the base has three existing errors (`invisible_characters` in chat/socket.rs and two `never_loop` errors in cli/lifecycle.rs). Targeted lint runs allow those two known lint categories; other diagnostics remain enabled.

## Limits and follow-up

The actual new Alex token scope and whether the two entries belong to one provider account cannot be established from the permitted operational logs. Existing successful-poll logs did not name account ids. This patch logs account id and success/failure without credentials.

Claude has no per-project account allowlist. Nxsys business-only remains manager policy. Follow-up proposal: project `claudeAccountIds` setting, enforced by selection and explicit switching, exposed through a scoped Assistant settings tool with approval when widening access. Not implemented here.
