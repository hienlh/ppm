# P1-P7 route coverage

**Gate open.** 360 of 360 method/route pairs were probed on the Rust listener and on the pinned TypeScript listener. **135 returned 501** on Rust (P1 9; P5 85; P6 14; shared 27). The listener never stopped answering, the process stayed up with no panic, and the capacity checks passed. WebSocket results are at the end: three upgrades differ (all on the chat socket) and four more upgrades match but behave differently after opening.

## Run record

| Item | Value |
|---|---|
| TypeScript pin | `b22b8718a85105537545ea20077409a2586a75a9`, `git archive src packages package.json` sha256 `863270fe0356ddab6dd9fc1e17f0b3255a679c8ed96d7b79c3fd776e0626efbc` |
| Rust fixture binary (copied) | `target/fixture/ppm-server`, sha256 `e1ad9b4232558d1b10a88505648cd1b6f758bf6714ccfd864e8b14259893929c`, from `~/.cache/ppm-rs-main-fixture/ppm-server`, whose `.build` file then recorded head `cd9add5538a17a5043e7a4ca25d81c46e06e5aed`. The cache entry has since been replaced (sha256 `5428ef26bc8a16ace69bdf1cd2f854f1f18a7d28ead86083ec97e24e450634c4`, head `7a5c25b1`); this run used the copy, not the new one. |
| Web build (copied, read-only) | `dist/web` from the main checkout's build, tree sha256 `5af55709a647203adc2fe563f338ec03d84c4d54bc67d2c1d5422ec7c9ad8d4f`; this checkout has no build of its own |
| Probe | `tests/contracts/p1-p7-route-coverage.mjs` sha256 `21592141b825812feb33732fcd265e2039b2d6f634be4af212492aedb7578da3` |
| Runner | `PORT_RUST=8383 PORT_REFERENCE=8385 PPM_RS_BINARY=<copy> tests/contracts/run-on-private-ports.sh p1-p7-route-coverage`; `run-p1.sh` sha256 `5373a2561cb7b589f8054f9d3f44999ddb573bfc3e6c580aae6607729a609e16` |
| Ports | Rust 8383, TypeScript 8385, inside one private network namespace. Both free on the host before and after. |
| Data | A fresh scratch `PPM_HOME` and `PPM_RS_HOME` in a new `mktemp -d`, removed on exit. Nothing under `~/.ppm`, `~/.ppm-rs` or `~/.ppm-rs-try` was read or written by the run. |
| Limits | `systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0`. No cargo, no build. |
| Isolation, printed from inside | `interfaces=lo  home-dirs=[] real-ppm-dirs=[] pids=7 uid=1000`; `listeners=0100007F:20C1 0100007F:20BF ` (hex ports 0x20BF = 8383 Rust, 0x20C1 = 8385 TS). `bwrap --unshare-all --clearenv --die-with-parent`, tmpfs `/tmp`, read-only mounts of `/usr`, `/etc`, the pinned source copy, `dist/web`, the three tool binaries and the contract scripts; only `/scratch` is writable. |
| Listener identity | The probe reads each server's own token from its own database (`/scratch/rust/ppm-rs.db` for 8383, `/scratch/reference/ppm.db` for 8385) and registers its project on each before probing. A listener that was not that server would not accept the token. |
| Rust process after the run | `alive pid=4 threads=135 fds=42 children=1`; `VmHWM:	  169716 kB VmRSS:	  169716 kB`; panics in its log: 0 |
| Probe exit code | 3 (gaps or false-green flags found). 0 is clean; 1 is a dead listener or failed capacity check. |

The audit checkout started from `3875657`. The copied binary's build record names its descendant `cd9add55`. The SHA-256 above identifies the executable used for these measurements.

## How to read it

- Pairs come from the flattened Hono router, dumped just before the listener opens. The dump holds 812 registrations; the sweep covers the P1-P7 families, plus the `settings`, `system` and `notifications` families that PLAN.md splits between P1, P8 and P10 (phase `shared`; the phase cannot be told from the path). The 15 `ALL` registrations on a prefix are middleware and are listed at the end. P8 to P10 families are not probed here.
- Writes send `{}`. A 400 or 404 on both servers shows the route is mounted, not that it works. Contract suites own behavior.
- `Rust` and `TS` are the statuses from the same request. Where they differ the row is flagged rather than accepted.
- A 501 is the Rust catch-all for an unimplemented family. Per PLAN.md the credential writes in `accounts` and `codex-accounts` return 501 through P6 on purpose; they stay listed because they are still 501.

## False greens

| Check | Result |
|---|---|
| `/api` path answered with HTML (`HTML-FALSE-GREEN`) | none (0) |
| Mounted method answered 405 where TS routes it (`405-FALSE-GREEN`) | **15 rows**; each looks reachable and is not |
| Empty-bodied axum 404 where TS answered (`ROUTE-MISS-404`) | none (0) |
| Status class differs from TS (`CLASS-DIFF`) | 16 rows |
| Same class, different status (`STATUS-DIFF`) | 12 rows |
| 5xx on Rust only (`5XX`) | 2 rows, both on `/api/extensions` (500 where TS answers 200) |
| 5xx on both (`5XX-BOTH`) | 5 rows: git publish, pull, push and stash, and the push notification test; causes not checked |
| Unmounted methods, 294 probes | Rust gives 405 where TS gives 404 on 173 (axum against Hono, never HTML); 501 on 121 (family not implemented); identical on none |
| Signed-in unknown `/api` path | Rust 501 JSON. TS answers GET with the HTML app shell (200) and POST with 404, so a client cannot rely on either. |
| Unknown `/ws/` path without an upgrade | Rust serves the HTML shell (200); TS answers 401. |

## Counts by phase

| Phase | Pairs | 501 | Flagged (not 501) | Rust = TS status |
|---|---:|---:|---:|---:|
| P1 | 22 | 9 | 0 | 13 |
| P2 | 48 | 0 | 3 | 45 |
| P3 | 1 | 0 | 0 | 1 |
| P4 | 53 | 0 | 4 | 53 |
| P5 | 119 | 85 | 5 | 29 |
| P6 | 17 | 14 | 0 | 3 |
| P7 | 20 | 0 | 3 | 17 |
| shared | 80 | 27 | 18 | 36 |

### HTTP routes

Flags: `GAP-501` not implemented; `HTML-FALSE-GREEN` an `/api` path answered with text/html; `405-FALSE-GREEN` Rust says method not allowed where TS routes it; `ROUTE-MISS-404` Rust answered an empty-bodied 404 (axum's default) where TS did not; `CLASS-DIFF` / `STATUS-DIFF` Rust and TS differ in status class / status; `5XX` Rust answered 5xx where TS did not, `5XX-BOTH` both did (no remote, no network); `DEAD`, `CRASHED-AFTER` the listener failed. Writes send `{}`; a 400 or 404 on both servers proves the route is mounted, not that it works.

| Phase | Route | Method | Rust | TS | Rust type | Flags |
|---|---|---|---:|---:|---|---|
| P1 | `/api/auth/check` | GET | 200 | 200 | application/json | - |
| P1 | `/api/feature-intros` | GET | 200 | 200 | application/json | - |
| P1 | `/api/feature-intros/:id/answer` | POST | 400 | 400 | application/json | - |
| P1 | `/api/feature-intros/:id/seen-in-settings` | POST | 404 | 404 | application/json | - |
| P1 | `/api/feature-intros/:id/skip` | POST | 404 | 404 | application/json | - |
| P1 | `/api/health` | GET | 200 | 200 | application/json | - |
| P1 | `/api/info` | GET | 200 | 200 | application/json | - |
| P1 | `/api/project/:projectName/workspace` | GET | 200 | 200 | application/json | - |
| P1 | `/api/project/:projectName/workspace` | PUT | 400 | 400 | application/json | - |
| P1 | `/api/projects` | GET | 200 | 200 | application/json | - |
| P1 | `/api/projects` | POST | 400 | 400 | application/json | - |
| P1 | `/api/projects/:name` | PATCH | 501 | 200 | application/json | GAP-501 |
| P1 | `/api/projects/:name/color` | PATCH | 501 | 200 | application/json | GAP-501 |
| P1 | `/api/projects/:name/image` | GET | 501 | 404 | application/json | GAP-501 |
| P1 | `/api/projects/:name/image` | POST | 501 | 400 | application/json | GAP-501 |
| P1 | `/api/projects/:name/settings` | GET | 200 | 200 | application/json | - |
| P1 | `/api/projects/:name/settings` | PATCH | 200 | 200 | application/json | - |
| P1 | `/api/projects/last-clone-dir` | GET | 501 | 200 | application/json | GAP-501 |
| P1 | `/api/projects/reorder` | PATCH | 501 | 400 | application/json | GAP-501 |
| P1 | `/api/projects/suggest-dirs` | GET | 501 | 200 | application/json | GAP-501 |
| P1 | `/api/projects/:name` | DELETE | 501 | 200 | application/json | GAP-501 |
| P1 | `/api/projects/:name/image` | DELETE | 501 | 404 | application/json | GAP-501 |
| P2 | `/api/fs/browse` | GET | 200 | 200 | application/json | - |
| P2 | `/api/fs/copy` | POST | 400 | 400 | application/json | - |
| P2 | `/api/fs/docx-html` | GET | 400 | 400 | application/json | - |
| P2 | `/api/fs/download/token` | POST | 400 | 400 | application/json | - |
| P2 | `/api/fs/list` | GET | 400 | 400 | application/json | - |
| P2 | `/api/fs/locate` | POST | 400 | 400 | application/json | - |
| P2 | `/api/fs/mkdir` | POST | 400 | 400 | application/json | - |
| P2 | `/api/fs/move` | POST | 400 | 400 | application/json | - |
| P2 | `/api/fs/probe` | GET | 400 | 400 | application/json | - |
| P2 | `/api/fs/raw` | GET | 400 | 400 | application/json | - |
| P2 | `/api/fs/read` | GET | 400 | 400 | application/json | - |
| P2 | `/api/fs/rename` | POST | 400 | 400 | application/json | - |
| P2 | `/api/fs/stat` | GET | 400 | 400 | application/json | - |
| P2 | `/api/fs/touch` | POST | 400 | 400 | application/json | - |
| P2 | `/api/fs/transcode` | GET | 400 | 400 | application/json | - |
| P2 | `/api/fs/upload` | PUT | 400 | 400 | application/json | - |
| P2 | `/api/fs/write` | PUT | 400 | 400 | application/json | - |
| P2 | `/api/fs/xlsx-sheet` | GET | 400 | 400 | application/json | - |
| P2 | `/api/html-preview` | POST | 400 | 400 | application/json | - |
| P2 | `/api/html-preview/content/:token/*` | GET | 404 | 404 | application/json | - |
| P2 | `/api/project/:projectName/files/compare` | GET | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/copy` | POST | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/create` | POST | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/docx-html` | GET | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/download/token` | POST | 200 | 200 | application/json | - |
| P2 | `/api/project/:projectName/files/download/zip` | GET | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/index` | GET | 200 | 200 | application/json | - |
| P2 | `/api/project/:projectName/files/index/search` | GET | 200 | 200 | application/json | - |
| P2 | `/api/project/:projectName/files/list` | GET | 200 | 200 | application/json | - |
| P2 | `/api/project/:projectName/files/list-batch` | POST | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/move` | POST | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/probe` | GET | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/raw` | GET | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/read` | GET | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/rename` | POST | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/replace` | POST | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/resolve` | GET | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/search` | GET | 200 | 200 | application/json | - |
| P2 | `/api/project/:projectName/files/transcode` | GET | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/tree` | GET | 200 | 200 | application/json | - |
| P2 | `/api/project/:projectName/files/upload` | POST | 400 | 400 | text/plain | - |
| P2 | `/api/project/:projectName/files/write` | PUT | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/xlsx-sheet` | GET | 400 | 400 | application/json | - |
| P2 | `/api/fs/delete` | DELETE | 415 | 400 | text/plain | STATUS-DIFF |
| P2 | `/api/fs/rmdir` | DELETE | 415 | 400 | text/plain | STATUS-DIFF |
| P2 | `/api/fs/transcode` | DELETE | 400 | 400 | application/json | - |
| P2 | `/api/project/:projectName/files/delete` | DELETE | 415 | 500 | text/plain | CLASS-DIFF |
| P2 | `/api/project/:projectName/files/transcode` | DELETE | 400 | 400 | application/json | - |
| P3 | `/api/project/:projectName/shell/run` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/blame` | GET | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/branch-diff` | GET | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/branch/create` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/branch/delete` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/branches` | GET | 200 | 200 | application/json | - |
| P4 | `/api/project/:projectName/git/changes` | GET | 200 | 200 | application/json | - |
| P4 | `/api/project/:projectName/git/changes/file` | GET | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/checkout` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/cherry-pick` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/commit` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/commit-draft` | GET | 200 | 200 | application/json | - |
| P4 | `/api/project/:projectName/git/commit-draft` | PUT | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/commit-line` | GET | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/commit-message` | POST | 409 | 409 | application/json | - |
| P4 | `/api/project/:projectName/git/commit/undo` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/diff` | GET | 200 | 200 | application/json | - |
| P4 | `/api/project/:projectName/git/diff-stat` | GET | 200 | 200 | application/json | - |
| P4 | `/api/project/:projectName/git/discard` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/discard-hunks` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/discard/undo` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/discards` | GET | 200 | 200 | application/json | - |
| P4 | `/api/project/:projectName/git/fetch` | POST | 200 | 200 | application/json | - |
| P4 | `/api/project/:projectName/git/file-blob` | GET | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/file-diff` | GET | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/file-full-diff` | GET | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/graph` | GET | 200 | 200 | application/json | - |
| P4 | `/api/project/:projectName/git/hunks` | GET | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/index-base` | GET | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/merge` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/operation/:action{abort\|continue}` | POST | 409 | 409 | application/json | - |
| P4 | `/api/project/:projectName/git/pr-url` | GET | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/publish` | POST | 500 | 500 | application/json | 5XX-BOTH |
| P4 | `/api/project/:projectName/git/pull` | POST | 500 | 500 | application/json | 5XX-BOTH |
| P4 | `/api/project/:projectName/git/push` | POST | 500 | 500 | application/json | 5XX-BOTH |
| P4 | `/api/project/:projectName/git/refs` | GET | 200 | 200 | application/json | - |
| P4 | `/api/project/:projectName/git/repos` | GET | 200 | 200 | application/json | - |
| P4 | `/api/project/:projectName/git/revert` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/stage` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/stage-hunks` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/stash` | POST | 500 | 500 | application/json | 5XX-BOTH |
| P4 | `/api/project/:projectName/git/stash/apply` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/stash/drop` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/stash/pop` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/stashes` | GET | 200 | 200 | application/json | - |
| P4 | `/api/project/:projectName/git/status` | GET | 200 | 200 | application/json | - |
| P4 | `/api/project/:projectName/git/tag` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/unstage` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/unstage-hunks` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/worktree/add` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/worktree/prune` | POST | 200 | 200 | application/json | - |
| P4 | `/api/project/:projectName/git/worktree/remove` | POST | 400 | 400 | application/json | - |
| P4 | `/api/project/:projectName/git/worktrees` | GET | 200 | 200 | application/json | - |
| P4 | `/api/projects/git/clone` | POST | 400 | 400 | application/json | - |
| P5 | `/api/accounts` | GET | 200 | 200 | application/json | - |
| P5 | `/api/accounts` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/accounts/:id` | PATCH | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/accounts/:id/limit-reset` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/accounts/:id/test-token` | POST | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/accounts/:id/usage` | GET | 200 | 200 | application/json | - |
| P5 | `/api/accounts/:id/usage-history` | GET | 200 | 200 | application/json | - |
| P5 | `/api/accounts/:id/verify` | POST | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/accounts/active` | GET | 200 | 200 | application/json | - |
| P5 | `/api/accounts/export` | POST | 501 | 403 | application/json | GAP-501 |
| P5 | `/api/accounts/import` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/accounts/oauth/callback` | GET | 501 | 302 | application/json | GAP-501 |
| P5 | `/api/accounts/oauth/exchange` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/accounts/oauth/refresh/:id` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/accounts/oauth/start` | GET | 501 | 302 | application/json | GAP-501 |
| P5 | `/api/accounts/oauth/url` | GET | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/accounts/pick` | POST | 200 | 200 | application/json | - |
| P5 | `/api/accounts/settings` | GET | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/accounts/settings` | PUT | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/accounts/test-export` | POST | 501 | 403 | application/json | GAP-501 |
| P5 | `/api/accounts/test-raw-token` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/accounts/usage` | GET | 200 | 200 | application/json | - |
| P5 | `/api/approval-rules` | GET | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/approval-rules/enabled` | PUT | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/chat/sessions/read` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/chat/sessions/running` | GET | 200 | 200 | application/json | - |
| P5 | `/api/chat/sessions/status` | GET | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/mcp-auth/callback` | GET | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/mcp-auth/flows/:id` | GET | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/mcp-auth/flows/:id/callback` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/mcp-auth/flows/:id/confirm` | POST | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/mcp-auth/start` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/mcp-auth/status` | GET | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/drafts/:sessionId` | GET | 200 | 200 | application/json | - |
| P5 | `/api/project/:projectName/chat/drafts/:sessionId` | PUT | 200 | 200 | application/json | - |
| P5 | `/api/project/:projectName/chat/pre-compact-messages` | GET | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/prepare` | POST | 200 | 200 | application/json | - |
| P5 | `/api/project/:projectName/chat/prewarm` | POST | 501 | 202 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/providers` | GET | 200 | 200 | application/json | - |
| P5 | `/api/project/:projectName/chat/providers/:providerId/effort-status` | GET | 404 | 404 | application/json | - |
| P5 | `/api/project/:projectName/chat/providers/:providerId/models` | GET | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/search` | GET | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions` | GET | 200 | 200 | application/json | - |
| P5 | `/api/project/:projectName/chat/sessions` | POST | 201 | 201 | application/json | - |
| P5 | `/api/project/:projectName/chat/sessions/:id` | PATCH | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/account` | PUT | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/archive` | PUT | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/bookmarks` | GET | 200 | 200 | application/json | - |
| P5 | `/api/project/:projectName/chat/sessions/:id/bookmarks/:turnId` | PUT | 400 | 400 | application/json | - |
| P5 | `/api/project/:projectName/chat/sessions/:id/cancel` | POST | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/context-usage` | GET | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/debug` | GET | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/design` | GET | 200 | 200 | application/json | - |
| P5 | `/api/project/:projectName/chat/sessions/:id/export.md` | GET | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/file-changes` | POST | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/file-changes/answer` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/file-changes/count` | GET | 200 | 200 | application/json | - |
| P5 | `/api/project/:projectName/chat/sessions/:id/file-changes/diff` | GET | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/file-changes/revert-turn` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/file-changes/reviewed` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/file-changes/turns` | GET | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/file-changes/undo` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/fork` | POST | 501 | 201 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/images` | GET | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/images/strip` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/links` | GET | 400 | 400 | application/json | - |
| P5 | `/api/project/:projectName/chat/sessions/:id/messages` | GET | 200 | 200 | application/json | - |
| P5 | `/api/project/:projectName/chat/sessions/:id/messages` | POST | 405 | 400 | - | 405-FALSE-GREEN, STATUS-DIFF |
| P5 | `/api/project/:projectName/chat/sessions/:id/pin` | PUT | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/read` | POST | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/side-question` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/stop-children` | POST | 400 | 400 | application/json | - |
| P5 | `/api/project/:projectName/chat/sessions/:id/stop-waiting` | POST | 400 | 400 | application/json | - |
| P5 | `/api/project/:projectName/chat/sessions/:id/tag` | PATCH | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/tasks` | GET | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/turn-window` | GET | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/turns` | GET | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/turns/:turnId` | GET | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/unread` | POST | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/usage` | GET | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/bulk-tag` | PATCH | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/running` | GET | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/unread` | GET | 200 | 200 | application/json | - |
| P5 | `/api/project/:projectName/chat/slash-items` | GET | 200 | 200 | application/json | - |
| P5 | `/api/project/:projectName/chat/slash-recents` | POST | 400 | 400 | application/json | - |
| P5 | `/api/project/:projectName/chat/upload` | POST | 501 | 400 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/uploads/:filename` | GET | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/usage` | GET | 200 | 200 | application/json | - |
| P5 | `/api/project/:projectName/tags` | GET | 200 | 200 | application/json | - |
| P5 | `/api/project/:projectName/tags` | POST | 405 | 400 | - | 405-FALSE-GREEN, STATUS-DIFF |
| P5 | `/api/project/:projectName/tags/:id` | PATCH | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/tags/default-tag` | PATCH | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/tags/reset` | POST | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/settings/mcp` | GET | 404 | 200 | application/json | CLASS-DIFF |
| P5 | `/api/settings/mcp` | POST | 405 | 400 | - | 405-FALSE-GREEN, STATUS-DIFF |
| P5 | `/api/settings/mcp/:name` | GET | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/settings/mcp/:name` | PUT | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/settings/mcp/import` | POST | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/settings/mcp/import/preview` | GET | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/tab-tools-mcp` | GET | 501 | 401 | application/json | GAP-501 |
| P5 | `/api/tab-tools-mcp` | HEAD | 501 | 401 | application/json | GAP-501 |
| P5 | `/api/tab-tools-mcp` | OPTIONS | 501 | 204 | application/json | GAP-501 |
| P5 | `/api/tab-tools-mcp` | PATCH | 501 | 401 | application/json | GAP-501 |
| P5 | `/api/tab-tools-mcp` | POST | 501 | 401 | application/json | GAP-501 |
| P5 | `/api/tab-tools-mcp` | PUT | 501 | 401 | application/json | GAP-501 |
| P5 | `/api/accounts/:id` | DELETE | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/approval-rules/:id` | DELETE | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/mcp-auth/flows/:id` | DELETE | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/drafts/:sessionId` | DELETE | 200 | 200 | application/json | - |
| P5 | `/api/project/:projectName/chat/sessions` | DELETE | 405 | 400 | - | 405-FALSE-GREEN, STATUS-DIFF |
| P5 | `/api/project/:projectName/chat/sessions/:id` | DELETE | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/bookmarks/:turnId` | DELETE | 400 | 400 | application/json | - |
| P5 | `/api/project/:projectName/chat/sessions/:id/pin` | DELETE | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/sessions/:id/tag` | DELETE | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/slash-items/cache` | DELETE | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/chat/uploads/:filename` | DELETE | 501 | 200 | application/json | GAP-501 |
| P5 | `/api/project/:projectName/tags/:id` | DELETE | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/settings/mcp/:name` | DELETE | 501 | 404 | application/json | GAP-501 |
| P5 | `/api/tab-tools-mcp` | DELETE | 501 | 401 | application/json | GAP-501 |
| P6 | `/api/codex-accounts` | GET | 200 | 200 | application/json | - |
| P6 | `/api/codex-accounts/:id` | PATCH | 501 | 400 | application/json | GAP-501 |
| P6 | `/api/codex-accounts/:id/reset-credit` | POST | 501 | 404 | application/json | GAP-501 |
| P6 | `/api/codex-accounts/api-key` | POST | 501 | 400 | application/json | GAP-501 |
| P6 | `/api/codex-accounts/browser-login` | POST | 501 | 400 | application/json | GAP-501 |
| P6 | `/api/codex-accounts/browser-login/:id/callback` | POST | 501 | 400 | application/json | GAP-501 |
| P6 | `/api/codex-accounts/browser-login/:id/status` | GET | 501 | 200 | application/json | GAP-501 |
| P6 | `/api/codex-accounts/device-login` | POST | 501 | 400 | application/json | GAP-501 |
| P6 | `/api/codex-accounts/device-login/:id/status` | GET | 501 | 200 | application/json | GAP-501 |
| P6 | `/api/codex-accounts/export` | POST | 501 | 403 | application/json | GAP-501 |
| P6 | `/api/codex-accounts/import` | POST | 501 | 400 | application/json | GAP-501 |
| P6 | `/api/codex-accounts/pick` | POST | 200 | 200 | application/json | - |
| P6 | `/api/codex-accounts/strategy` | PUT | 501 | 400 | application/json | GAP-501 |
| P6 | `/api/codex-accounts/usage` | GET | 200 | 200 | application/json | - |
| P6 | `/api/codex-accounts/:id` | DELETE | 501 | 200 | application/json | GAP-501 |
| P6 | `/api/codex-accounts/browser-login/:id` | DELETE | 501 | 200 | application/json | GAP-501 |
| P6 | `/api/codex-accounts/device-login/:id` | DELETE | 501 | 200 | application/json | GAP-501 |
| P7 | `/api/ext-mcp` | GET | 401 | 401 | application/json | - |
| P7 | `/api/ext-mcp` | HEAD | 401 | 401 | application/json | - |
| P7 | `/api/ext-mcp` | OPTIONS | 401 | 204 | application/json | CLASS-DIFF |
| P7 | `/api/ext-mcp` | PATCH | 401 | 401 | application/json | - |
| P7 | `/api/ext-mcp` | POST | 401 | 401 | application/json | - |
| P7 | `/api/ext-mcp` | PUT | 401 | 401 | application/json | - |
| P7 | `/api/extensions` | GET | 500 | 200 | application/json | 5XX, CLASS-DIFF |
| P7 | `/api/extensions/:id{.+}` | GET | 404 | 404 | application/json | - |
| P7 | `/api/extensions/:id{.+}` | PATCH | 400 | 400 | application/json | - |
| P7 | `/api/extensions/commands/execute` | POST | 400 | 400 | application/json | - |
| P7 | `/api/extensions/contributions` | GET | 200 | 200 | application/json | - |
| P7 | `/api/extensions/dev-link` | POST | 400 | 400 | application/json | - |
| P7 | `/api/extensions/install` | POST | 400 | 400 | application/json | - |
| P7 | `/api/lsp/install` | POST | 400 | 400 | application/json | - |
| P7 | `/api/lsp/servers` | GET | 200 | 200 | application/json | - |
| P7 | `/api/lsp/uninstall` | POST | 400 | 400 | application/json | - |
| P7 | `/api/project/:projectName/lsp/install` | POST | 400 | 400 | application/json | - |
| P7 | `/api/project/:projectName/lsp/status` | GET | 200 | 200 | application/json | - |
| P7 | `/api/ext-mcp` | DELETE | 401 | 401 | application/json | - |
| P7 | `/api/extensions/:id{.+}` | DELETE | 500 | 200 | application/json | 5XX, CLASS-DIFF |
| shared | `/api/notifications/fcm` | GET | 200 | 200 | application/json | - |
| shared | `/api/notifications/fcm` | PUT | 400 | 400 | application/json | - |
| shared | `/api/notifications/feed` | GET | 200 | 200 | application/json | - |
| shared | `/api/notifications/feed/:id/read` | POST | 404 | 404 | application/json | - |
| shared | `/api/notifications/feed/:id/unread` | POST | 404 | 404 | application/json | - |
| shared | `/api/notifications/feed/read-all` | POST | 200 | 200 | application/json | - |
| shared | `/api/notifications/ntfy` | GET | 200 | 200 | application/json | - |
| shared | `/api/notifications/ntfy` | PUT | 400 | 400 | application/json | - |
| shared | `/api/notifications/ntfy/test` | POST | 400 | 400 | application/json | - |
| shared | `/api/notifications/push` | GET | 200 | 200 | application/json | - |
| shared | `/api/notifications/push/subscribe` | POST | 400 | 400 | application/json | - |
| shared | `/api/notifications/push/test` | POST | 502 | 502 | application/json | 5XX-BOTH |
| shared | `/api/notifications/push/unsubscribe` | POST | 400 | 400 | application/json | - |
| shared | `/api/notifications/settings` | GET | 200 | 200 | application/json | - |
| shared | `/api/notifications/settings` | PUT | 200 | 200 | application/json | - |
| shared | `/api/notifications/telegram` | GET | 200 | 200 | application/json | - |
| shared | `/api/notifications/telegram/connect` | POST | 400 | 400 | application/json | - |
| shared | `/api/settings/ai` | GET | 200 | 200 | application/json | - |
| shared | `/api/settings/ai` | PUT | 200 | 200 | application/json | - |
| shared | `/api/settings/ai/providers/:id/effort-status` | GET | 501 | 404 | application/json | GAP-501 |
| shared | `/api/settings/ai/providers/:id/models` | GET | 501 | 404 | application/json | GAP-501 |
| shared | `/api/settings/ai/providers/:id/probe` | POST | 501 | 400 | application/json | GAP-501 |
| shared | `/api/settings/ai/providers/antigravity/account` | GET | 501 | 200 | application/json | GAP-501 |
| shared | `/api/settings/ai/providers/status` | GET | 501 | 200 | application/json | GAP-501 |
| shared | `/api/settings/approval-rules` | GET | 404 | 200 | application/json | CLASS-DIFF |
| shared | `/api/settings/auth/password` | PUT | 501 | 403 | application/json | GAP-501 |
| shared | `/api/settings/clawbot` | GET | 404 | 200 | application/json | CLASS-DIFF |
| shared | `/api/settings/clawbot` | PUT | 405 | 200 | - | 405-FALSE-GREEN, CLASS-DIFF |
| shared | `/api/settings/clawbot/paired` | GET | 501 | 200 | application/json | GAP-501 |
| shared | `/api/settings/clawbot/telegram` | GET | 501 | 200 | application/json | GAP-501 |
| shared | `/api/settings/clawbot/telegram` | PUT | 501 | 200 | application/json | GAP-501 |
| shared | `/api/settings/clawbot/telegram/connect` | POST | 501 | 400 | application/json | GAP-501 |
| shared | `/api/settings/config-key` | PUT | 405 | 400 | - | 405-FALSE-GREEN, STATUS-DIFF |
| shared | `/api/settings/design` | GET | 404 | 200 | application/json | CLASS-DIFF |
| shared | `/api/settings/design` | PUT | 405 | 400 | - | 405-FALSE-GREEN, STATUS-DIFF |
| shared | `/api/settings/design/skill` | POST | 501 | 500 | application/json | GAP-501 |
| shared | `/api/settings/device-name` | PUT | 405 | 400 | - | 405-FALSE-GREEN, STATUS-DIFF |
| shared | `/api/settings/files` | GET | 200 | 200 | application/json | - |
| shared | `/api/settings/files` | PATCH | 200 | 200 | application/json | - |
| shared | `/api/settings/keybindings` | GET | 200 | 200 | application/json | - |
| shared | `/api/settings/keybindings` | PUT | 405 | 200 | - | 405-FALSE-GREEN, CLASS-DIFF |
| shared | `/api/settings/proxy` | GET | 404 | 200 | application/json | CLASS-DIFF |
| shared | `/api/settings/proxy` | PUT | 405 | 200 | - | 405-FALSE-GREEN, CLASS-DIFF |
| shared | `/api/settings/query-audit` | GET | 404 | 200 | application/json | CLASS-DIFF |
| shared | `/api/settings/query-audit` | PUT | 405 | 200 | - | 405-FALSE-GREEN, CLASS-DIFF |
| shared | `/api/settings/session-trace` | PUT | 405 | 200 | - | 405-FALSE-GREEN, CLASS-DIFF |
| shared | `/api/settings/storage` | GET | 404 | 200 | application/json | CLASS-DIFF |
| shared | `/api/settings/telegram` | GET | 200 | 200 | application/json | - |
| shared | `/api/settings/telegram` | PUT | 200 | 200 | application/json | - |
| shared | `/api/settings/telegram/test` | POST | 400 | 400 | application/json | - |
| shared | `/api/settings/theme` | GET | 200 | 200 | application/json | - |
| shared | `/api/settings/theme` | PUT | 405 | 400 | - | 405-FALSE-GREEN, STATUS-DIFF |
| shared | `/api/settings/themes` | GET | 200 | 200 | application/json | - |
| shared | `/api/settings/themes` | POST | 405 | 400 | - | 405-FALSE-GREEN, STATUS-DIFF |
| shared | `/api/settings/themes/:id` | PATCH | 501 | 400 | application/json | GAP-501 |
| shared | `/api/settings/ui-prefs` | GET | 200 | 200 | application/json | - |
| shared | `/api/settings/ui-prefs` | PUT | 200 | 200 | application/json | - |
| shared | `/api/system/app-icon/:id` | GET | 501 | 404 | application/json | GAP-501 |
| shared | `/api/system/event-loop` | GET | 501 | 200 | application/json | GAP-501 |
| shared | `/api/system/hardware` | GET | 501 | 200 | application/json | GAP-501 |
| shared | `/api/system/host` | GET | 501 | 200 | application/json | GAP-501 |
| shared | `/api/system/resources` | GET | 501 | 200 | application/json | GAP-501 |
| shared | `/api/system/resources/kill` | POST | 501 | 400 | application/json | GAP-501 |
| shared | `/api/system/resources/process/:pid` | GET | 501 | 404 | application/json | GAP-501 |
| shared | `/api/system/resources/signal` | POST | 501 | 400 | application/json | GAP-501 |
| shared | `/api/system/resources/stream` | GET | 200 | 200 | text/event-stream | - |
| shared | `/api/system/resources/stream/:sid/ping` | POST | 404 | 404 | application/json | - |
| shared | `/api/system/services` | GET | 501 | 200 | application/json | GAP-501 |
| shared | `/api/system/services/:scope/:unit` | GET | 501 | 400 | application/json | GAP-501 |
| shared | `/api/system/services/:scope/:unit/:action` | POST | 501 | 400 | application/json | GAP-501 |
| shared | `/api/notifications/fcm` | DELETE | 200 | 200 | application/json | - |
| shared | `/api/notifications/ntfy` | DELETE | 200 | 200 | application/json | - |
| shared | `/api/notifications/telegram/chats/:chatId` | DELETE | 404 | 404 | application/json | - |
| shared | `/api/notifications/telegram/connect` | DELETE | 200 | 200 | application/json | - |
| shared | `/api/settings/approval-rules` | DELETE | 405 | 400 | - | 405-FALSE-GREEN, STATUS-DIFF |
| shared | `/api/settings/clawbot/paired/:chatId` | DELETE | 501 | 200 | application/json | GAP-501 |
| shared | `/api/settings/clawbot/telegram/connect` | DELETE | 501 | 200 | application/json | GAP-501 |
| shared | `/api/settings/query-audit/logs` | DELETE | 501 | 200 | application/json | GAP-501 |
| shared | `/api/settings/themes/:id` | DELETE | 501 | 400 | application/json | GAP-501 |
| shared | `/api/system/resources/stream/:sid` | DELETE | 200 | 200 | application/json | - |

### Unmounted-method probes

One method the TS server does not mount on each path. Both servers must refuse it alike, and never with HTML.

| Route | Method | Rust | TS | Result |
|---|---|---:|---:|---|
| `/api/accounts` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/accounts/:id` | PUT | 501 | 404 | 501 (family not implemented) |
| `/api/accounts/:id/limit-reset` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/accounts/:id/test-token` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/accounts/:id/usage` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/accounts/:id/usage-history` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/accounts/:id/verify` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/accounts/active` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/accounts/export` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/accounts/import` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/accounts/oauth/callback` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/accounts/oauth/exchange` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/accounts/oauth/refresh/:id` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/accounts/oauth/start` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/accounts/oauth/url` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/accounts/pick` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/accounts/settings` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/accounts/test-export` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/accounts/test-raw-token` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/accounts/usage` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/approval-rules` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/approval-rules/:id` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/approval-rules/enabled` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/auth/check` | PATCH | 405 | 404 | DIFF |
| `/api/chat/sessions/read` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/chat/sessions/running` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/chat/sessions/status` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/codex-accounts` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/codex-accounts/:id` | PUT | 501 | 404 | 501 (family not implemented) |
| `/api/codex-accounts/:id/reset-credit` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/codex-accounts/api-key` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/codex-accounts/browser-login` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/codex-accounts/browser-login/:id` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/codex-accounts/browser-login/:id/callback` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/codex-accounts/browser-login/:id/status` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/codex-accounts/device-login` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/codex-accounts/device-login/:id` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/codex-accounts/device-login/:id/status` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/codex-accounts/export` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/codex-accounts/import` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/codex-accounts/pick` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/codex-accounts/strategy` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/codex-accounts/usage` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/extensions` | PATCH | 405 | 404 | DIFF |
| `/api/extensions/:id{.+}` | PUT | 405 | 404 | DIFF |
| `/api/extensions/commands/execute` | PATCH | 405 | 400 | DIFF |
| `/api/extensions/contributions` | PATCH | 405 | 400 | DIFF |
| `/api/extensions/dev-link` | PATCH | 405 | 400 | DIFF |
| `/api/extensions/install` | PATCH | 405 | 400 | DIFF |
| `/api/feature-intros` | PATCH | 405 | 404 | DIFF |
| `/api/feature-intros/:id/answer` | PATCH | 405 | 404 | DIFF |
| `/api/feature-intros/:id/seen-in-settings` | PATCH | 405 | 404 | DIFF |
| `/api/feature-intros/:id/skip` | PATCH | 405 | 404 | DIFF |
| `/api/fs/browse` | PATCH | 405 | 404 | DIFF |
| `/api/fs/copy` | PATCH | 405 | 404 | DIFF |
| `/api/fs/delete` | PATCH | 405 | 404 | DIFF |
| `/api/fs/docx-html` | PATCH | 405 | 404 | DIFF |
| `/api/fs/download/token` | PATCH | 405 | 404 | DIFF |
| `/api/fs/list` | PATCH | 405 | 404 | DIFF |
| `/api/fs/locate` | PATCH | 405 | 404 | DIFF |
| `/api/fs/mkdir` | PATCH | 405 | 404 | DIFF |
| `/api/fs/move` | PATCH | 405 | 404 | DIFF |
| `/api/fs/probe` | PATCH | 405 | 404 | DIFF |
| `/api/fs/raw` | PATCH | 405 | 404 | DIFF |
| `/api/fs/read` | PATCH | 405 | 404 | DIFF |
| `/api/fs/rename` | PATCH | 405 | 404 | DIFF |
| `/api/fs/rmdir` | PATCH | 405 | 404 | DIFF |
| `/api/fs/stat` | PATCH | 405 | 404 | DIFF |
| `/api/fs/touch` | PATCH | 405 | 404 | DIFF |
| `/api/fs/transcode` | PATCH | 405 | 404 | DIFF |
| `/api/fs/upload` | PATCH | 405 | 404 | DIFF |
| `/api/fs/write` | PATCH | 405 | 404 | DIFF |
| `/api/fs/xlsx-sheet` | PATCH | 405 | 404 | DIFF |
| `/api/health` | PATCH | 405 | 404 | DIFF |
| `/api/html-preview` | PATCH | 405 | 404 | DIFF |
| `/api/html-preview/content/:token/*` | PATCH | 405 | 404 | DIFF |
| `/api/info` | PATCH | 405 | 404 | DIFF |
| `/api/lsp/install` | PATCH | 405 | 404 | DIFF |
| `/api/lsp/servers` | PATCH | 405 | 404 | DIFF |
| `/api/lsp/uninstall` | PATCH | 405 | 404 | DIFF |
| `/api/mcp-auth/callback` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/mcp-auth/flows/:id` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/mcp-auth/flows/:id/callback` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/mcp-auth/flows/:id/confirm` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/mcp-auth/start` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/mcp-auth/status` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/notifications/fcm` | PATCH | 405 | 404 | DIFF |
| `/api/notifications/feed` | PATCH | 405 | 404 | DIFF |
| `/api/notifications/feed/:id/read` | PATCH | 405 | 404 | DIFF |
| `/api/notifications/feed/:id/unread` | PATCH | 405 | 404 | DIFF |
| `/api/notifications/feed/read-all` | PATCH | 405 | 404 | DIFF |
| `/api/notifications/ntfy` | PATCH | 405 | 404 | DIFF |
| `/api/notifications/ntfy/test` | PATCH | 405 | 404 | DIFF |
| `/api/notifications/push` | PATCH | 405 | 404 | DIFF |
| `/api/notifications/push/subscribe` | PATCH | 405 | 404 | DIFF |
| `/api/notifications/push/test` | PATCH | 405 | 404 | DIFF |
| `/api/notifications/push/unsubscribe` | PATCH | 405 | 404 | DIFF |
| `/api/notifications/settings` | PATCH | 405 | 404 | DIFF |
| `/api/notifications/telegram` | PATCH | 405 | 404 | DIFF |
| `/api/notifications/telegram/chats/:chatId` | PATCH | 405 | 404 | DIFF |
| `/api/notifications/telegram/connect` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/drafts/:sessionId` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/pre-compact-messages` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/prepare` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/prewarm` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/providers` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/providers/:providerId/effort-status` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/providers/:providerId/models` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/search` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/sessions/:id` | PUT | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/account` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/archive` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/bookmarks` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/sessions/:id/bookmarks/:turnId` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/sessions/:id/cancel` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/context-usage` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/debug` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/design` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/sessions/:id/export.md` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/file-changes` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/file-changes/answer` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/file-changes/count` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/sessions/:id/file-changes/diff` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/file-changes/revert-turn` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/file-changes/reviewed` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/file-changes/turns` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/file-changes/undo` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/fork` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/images` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/images/strip` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/links` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/sessions/:id/messages` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/sessions/:id/pin` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/read` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/side-question` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/stop-children` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/sessions/:id/stop-waiting` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/sessions/:id/tag` | PUT | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/tasks` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/turn-window` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/turns` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/turns/:turnId` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/unread` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/:id/usage` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/bulk-tag` | PUT | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/running` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/sessions/unread` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/slash-items` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/slash-items/cache` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/slash-recents` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/chat/upload` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/uploads/:filename` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/chat/usage` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/compare` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/copy` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/create` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/delete` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/docx-html` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/download/token` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/download/zip` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/index` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/index/search` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/list` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/list-batch` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/move` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/probe` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/raw` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/read` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/rename` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/replace` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/resolve` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/search` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/transcode` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/tree` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/upload` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/write` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/files/xlsx-sheet` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/blame` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/branch-diff` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/branch/create` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/branch/delete` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/branches` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/changes` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/changes/file` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/checkout` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/cherry-pick` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/commit` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/commit-draft` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/commit-line` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/commit-message` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/commit/undo` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/diff` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/diff-stat` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/discard` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/discard-hunks` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/discard/undo` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/discards` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/fetch` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/file-blob` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/file-diff` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/file-full-diff` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/graph` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/hunks` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/index-base` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/merge` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/operation/:action{abort\|continue}` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/pr-url` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/publish` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/pull` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/push` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/refs` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/repos` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/revert` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/stage` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/stage-hunks` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/stash` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/stash/apply` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/stash/drop` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/stash/pop` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/stashes` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/status` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/tag` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/unstage` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/unstage-hunks` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/worktree/add` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/worktree/prune` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/worktree/remove` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/git/worktrees` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/lsp/install` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/lsp/status` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/shell/run` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/tags` | PATCH | 405 | 404 | DIFF |
| `/api/project/:projectName/tags/:id` | PUT | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/tags/default-tag` | PUT | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/tags/reset` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/project/:projectName/workspace` | PATCH | 405 | 404 | DIFF |
| `/api/projects` | PATCH | 405 | 404 | DIFF |
| `/api/projects/:name` | PUT | 501 | 404 | 501 (family not implemented) |
| `/api/projects/:name/color` | PUT | 501 | 404 | 501 (family not implemented) |
| `/api/projects/:name/image` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/projects/:name/settings` | PUT | 405 | 404 | DIFF |
| `/api/projects/git/clone` | PATCH | 405 | 404 | DIFF |
| `/api/projects/last-clone-dir` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/projects/reorder` | PUT | 501 | 404 | 501 (family not implemented) |
| `/api/projects/suggest-dirs` | PATCH | 501 | 400 | 501 (family not implemented) |
| `/api/settings/ai` | PATCH | 405 | 404 | DIFF |
| `/api/settings/ai/providers/:id/effort-status` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/ai/providers/:id/models` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/ai/providers/:id/probe` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/ai/providers/antigravity/account` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/ai/providers/status` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/approval-rules` | PATCH | 405 | 404 | DIFF |
| `/api/settings/auth/password` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/clawbot` | PATCH | 405 | 404 | DIFF |
| `/api/settings/clawbot/paired` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/clawbot/paired/:chatId` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/clawbot/telegram` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/clawbot/telegram/connect` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/config-key` | PATCH | 405 | 404 | DIFF |
| `/api/settings/design` | PATCH | 405 | 404 | DIFF |
| `/api/settings/design/skill` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/device-name` | PATCH | 405 | 404 | DIFF |
| `/api/settings/files` | PUT | 405 | 404 | DIFF |
| `/api/settings/keybindings` | PATCH | 405 | 404 | DIFF |
| `/api/settings/mcp` | PATCH | 405 | 404 | DIFF |
| `/api/settings/mcp/:name` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/mcp/import` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/mcp/import/preview` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/proxy` | PATCH | 405 | 404 | DIFF |
| `/api/settings/query-audit` | PATCH | 405 | 404 | DIFF |
| `/api/settings/query-audit/logs` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/settings/session-trace` | PATCH | 405 | 404 | DIFF |
| `/api/settings/storage` | PATCH | 405 | 404 | DIFF |
| `/api/settings/telegram` | PATCH | 405 | 404 | DIFF |
| `/api/settings/telegram/test` | PATCH | 405 | 404 | DIFF |
| `/api/settings/theme` | PATCH | 405 | 404 | DIFF |
| `/api/settings/themes` | PATCH | 405 | 404 | DIFF |
| `/api/settings/themes/:id` | PUT | 501 | 404 | 501 (family not implemented) |
| `/api/settings/ui-prefs` | PATCH | 405 | 404 | DIFF |
| `/api/system/app-icon/:id` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/system/event-loop` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/system/hardware` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/system/host` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/system/resources` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/system/resources/kill` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/system/resources/process/:pid` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/system/resources/signal` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/system/resources/stream` | PATCH | 405 | 404 | DIFF |
| `/api/system/resources/stream/:sid` | PATCH | 405 | 404 | DIFF |
| `/api/system/resources/stream/:sid/ping` | PATCH | 405 | 404 | DIFF |
| `/api/system/services` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/system/services/:scope/:unit` | PATCH | 501 | 404 | 501 (family not implemented) |
| `/api/system/services/:scope/:unit/:action` | PATCH | 501 | 404 | 501 (family not implemented) |

### Static and fallback paths

| Probe | Method | Path | Rust | TS | Rust type | TS type |
|---|---|---|---:|---:|---|---|
| app shell | GET | `/` | 200 | 200 | text/html | text/html |
| deep link whose tail looks like a file | GET | `/project/coverage-project/editor/src/main.js` | 200 | 200 | text/html | text/html |
| missing hashed chunk must not be HTML | GET | `/assets/missing-0000.js` | 404 | 404 | text/plain | text/plain |
| unknown API path | GET | `/api/no-such-route` | 401 | 401 | application/json | application/json |
| unknown API path, POST | POST | `/api/no-such-route` | 401 | 401 | application/json | application/json |
| unknown API path, signed in | GET | `/api/no-such-route` | 501 | 200 | application/json | text/html |
| unknown API path, POST, signed in | POST | `/api/no-such-route` | 501 | 404 | application/json | text/plain |
| unknown project API path, signed in | GET | `/api/project/coverage-project/no-such-route` | 501 | 404 | application/json | application/json |
| unknown ws path without upgrade | GET | `/ws/nope` | 200 | 401 | text/html | text/plain |
| HEAD shell | HEAD | `/` | 200 | 200 | text/html | text/html |

### WebSocket upgrades

| Phase | Path | Token | Rust | TS | Result |
|---|---|---|---|---|---|
| P1 | `/ws/health` | no | 101 close 1006 | 101 close 1008 | same upgrade, different close or first frame |
| P1 | `/ws/global` | yes | 101 close 1000 first=text:{"type":"global_ready"} | 101 close 1000 first=text:{"type":"global_ready"} | same |
| P1 (no token) | `/ws/global` | no | refused close 1002 (error) | refused close 1002 (error) | same |
| P7 | `/ws/extensions` | yes | 101 close 1000 | 101 close 1000 | same |
| P7 (no token) | `/ws/extensions` | no | refused close 1002 (error) | refused close 1002 (error) | same |
| P3 | `/ws/project/coverage-project/terminal/9371` | yes | 101 close 1000 first=text:{"id":"7cf5fbd6-a3cb-402 | 101 close 1000 first=text:{"type":"error","message | same upgrade, different close or first frame |
| P3 (no token) | `/ws/project/coverage-project/terminal/9371` | no | refused close 1002 (error) | refused close 1002 (error) | same |
| P5 | `/ws/project/coverage-project/chat/9371?providerId=claude` | yes | refused close 1002 (error) | 101 close 1000 first=text:{"type":"session_state", | DIFF |
| P6 | `/ws/project/coverage-project/chat/9371?providerId=codex` | yes | refused close 1002 (error) | 101 close 1000 first=text:{"type":"session_state", | DIFF |
| P5/P6 (no providerId) | `/ws/project/coverage-project/chat/9371` | yes | refused close 1002 (error) | 101 close 1000 first=text:{"type":"session_state", | DIFF |
| P5 (no token) | `/ws/project/coverage-project/chat/9371?providerId=claude` | no | refused close 1002 (error) | refused close 1002 (error) | same |
| P7 | `/ws/project/coverage-project/lsp` | yes | 101 close 1000 first=text:{"t":"hello"} | 101 close 1008 | same upgrade, different close or first frame |
| P7 (no token) | `/ws/project/coverage-project/lsp` | no | refused close 1002 (error) | refused close 1002 (error) | same |
| unknown type | `/ws/project/coverage-project/bogus/1` | yes | refused close 1002 (error) | refused close 1002 (error) | same |
| unknown project | `/ws/project/no-such-project/terminal/9371` | yes | 101 close 1006 first=text:{"message":"Project not  | 101 close 1000 first=text:{"type":"error","message | same upgrade, different close or first frame |

### Capacity and crash checks

| Check | Result | Detail |
|---|---|---|
| 300 concurrent GET /api/health | pass | 300/300 ok, p99 1134 ms |
| 100 concurrent GET /api/projects | pass | 100/100 ok, p99 541 ms |
| 6 MiB JSON body to a JSON route answers (no crash) | pass | 1/1 ok, p99 1 ms, HTTP 415 |
| 50 concurrent /ws/health upgrades | pass | 50/50 ok |
| listener answers /api/health after all probes | pass | 1/1 ok |

Health was polled on both listeners after every route; neither stopped answering at any point.

### Skipped ALL registrations

`/api/settings/*`, `/api/notifications/*`, `/api/accounts/*`, `/api/codex-accounts/*`, `/api/projects/*`, `/api/project/:projectName/chat/sessions`, `/api/project/:projectName/chat/sessions/:id`, `/api/project/:projectName/chat/sessions/:id/pin`, `/api/project/:projectName/chat/sessions/:id/tag`, `/api/project/:projectName/chat/sessions/:id/account`, `/api/project/:projectName/chat/sessions/:id/fork`, `/api/project/:projectName/tags/*`, `/api/project/:projectName/git/*`, `/api/project/:projectName/git/*`, `/api/extensions/*`
