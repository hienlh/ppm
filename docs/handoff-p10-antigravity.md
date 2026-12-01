# P10 provider handoff

The branch is `p10-antigravity` in `~/Projects/ppm-rs-antigravity`. The pinned TypeScript reference is `b22b8718` in `~/Projects/ppm`. The last rebase brought in main at `e9104613`. The tree was clean immediately before this handoff.

| Work | Current commit | Evidence |
| --- | --- | --- |
| Fake provider Edit, stored write history, revert and undo | `97e3b676`, integrated on main via `24e24bc5` | `basic-provider-file-capture` checks the baseline, trace and file bytes after revert and undo. |
| Antigravity account list, CLI usage, pick, strategy, status and removal | `6332bf1f` (previously `449e0df6`) | `basic-antigravity-accounts` passed 18 paired comparisons on ports 8313/8315 on the build that included login. |
| CLI login | `c9e797b9` (previously `53a6e7ba`) | The same suite also asserts pending status, rejection of a fake code and successful exchange with the expected account ID and label on both servers. These assertions are outside the printed count of 18. |

The tested binary preceded formatting and the latest rebase. Rebuild and rerun before accepting these hashes. The fake CLI and runner are `tests/contracts/fixture-agy.py` and `tests/contracts/run-p1.sh`. Extend `tests/contracts/basic-antigravity-accounts.mjs` for login and metadata. Keep provider homes, tokens and executables inside the fixture sandbox. Run the existing preflight and retain CPU, memory and swap limits. Coder ports are 8313/8315. Independent reviewer ports are 8295/8297 with a separate Cargo target.

## Remaining work

- **Language-server metadata and usage.** Port discovery and RPC behavior from `src/providers/antigravity/antigravity-connection.ts` and `antigravity-usage.ts`. Use a fake peer for `GetUserStatus` and `RetrieveUserQuotaSummary`. Check name, email and plan on login and relogin, CLI fallback, and the usage panel. Compare lifecycle and headers with `src/services/antigravity-account-login.ts` and `src/server/routes/antigravity-accounts.ts`, including concurrent callback/cancel and cleanup on failure.
- **Antigravity chat.** Read `src/providers/antigravity/CLAUDE.md`, `antigravity-provider.ts`, `acp-client.ts`, `acp-launch.ts`, `acp-event-mapper.ts` and `antigravity-history.ts`. Rust still refuses this transport. Extend the fake agy with an ACP stdio peer and exercise normal session creation and WebSocket turns, including resume without replay, identity, permissions, errors and cancellation. Keep the unavailable-provider fixture.
- **Cursor.** Port `src/providers/cursor-cli/cursor-provider.ts`, `cursor-event-mapper.ts` and `cursor-history.ts`. Use a fake CLI and pair registration, ordinary turns, history/resume and failure paths. Run both provider suites before merge.
