# ppm/382 phase 3: PPM side of "admin screens open over Tailscale with no passkey"

Branch `feat/ppm382-admin-unlock-ppm-side`, on the release tip `21f4baf72`. Code commits: `a0a1156c0` (Rust), `7960b02cb` (web), `495ff2fcf` and `0d07edd75` (review fixes); the rest is tests, docs and this report. The setting, the wire side and the viewer behaviour: `docs/console-host-admin-unlock.md`. Review: `plans/reports/review-ppm382-phase3.md`.

## Review fixes (round 2)

| Item | What changed |
|---|---|
| B1 | The framed page honours `intent` only from an `https:` page that is its real parent (`ev.origin` equals the ancestor origin the browser reports; unknown means no), once per page load, and signs in by itself at most once per load. Which pages may frame it is the service's `frame-ancestors` (phase 2 sends only the admin-set PPM origins, `'none'` without any). A page that cannot be framed finds no `ready` in 3 s: the box says admin screens open from a Tailscale device and shows the page's address with **Open**; opened on its own, the gate has one tap. |
| S1 | The wording says what holds: a guardrail, and the ceiling is the boundary. `PUT /api/console-host/admin-unlock` also refuses a request with no `Origin` (the `ppm` CLI, a bare curl). |
| S2 | Undo sends `expect` (the mode the card left) and gets 409 if the setting moved; Undo to `tailscale-device` asks what Settings asks; it is drawn only in the Assistant's own chat. I did not add a server-issued undo id: the project check plus `expect` was the reviewer's "or" option. |
| S3 | `remote_desktop_admin_unlock_set` on an older service is an error, never "Changed". |
| S6 | Run against the real phase 2 core (below). |
| N2 | Auto sign-in no longer comes back after each session. |
| S4, S5 | Not mine: phase 2 refuses a preference above the ceiling (verified, below); S4 stays a decision for the manager. |

## Checks

| Check | Result |
|---|---|
| Rust, Mac warm lane, `console_host,remote_desktop,settings_,assistant::` on `495ff2fcf` (Rust unchanged since) | exit 0, includes the new `expect`, Origin and older-service tests |
| Earlier Rust run on `7960b02cb` with `provider_lint` | 1297 passed, 1 failed: `provider_lint::tests::repo_scan` (`collab/create_kind.rs`, `collab/schedules.rs`, not in this diff, fails on the release tip too) |
| Plain `cargo build -p ppm-server` on `0d07edd75` | exit 0 |
| `cargo clippy` | exit 101 with an empty log, on the release tip too (environmental) |
| Windows cross build, `PPM_BUILD_SHA` = `0d07edd75308fd449b1771a0b9aebae35b779a64` | the full commit occurs 4 times in the exe; no older commit fragment |
| `tsc --noEmit` | clean |
| `bun test tests/web tests/unit` | 400 pass, 3 fail: the same cross-file failures as on the release tip (they pass alone and vary run to run). `remote-desktop-admin-unlock.test.tsx` + `remote-desktop-two-doors.test.tsx`: 29 pass. |
| E2E `admin-unlock-e2e.mjs` (scratch PPM, real Chrome, stand-in Console Host) | 19 checks: desktop 1280 and phone 390 (Settings, Unlock from an https PPM name that is not the service's, plain-http PPM gets one tap, passkey scan returns, HTTP refusals), ceiling below, older service, off the tailnet, page that cannot be framed (`frame-ancestors 'none'`) |
| E2E `admin-unlock-assistant-e2e.mjs`, Full mode on | 13 checks (cards, denial, approval, undo payload, ceiling, older service) |
| **E2E `admin-unlock-real-service-protocol.ts`**: the viewer's transport against the REAL core `214d81602` (SHA-256 `280FCB10…`), developer mode, loopback, synthetic screen, no input injected | 18 checks: `auth-tailscale` accepted when offered (full rights, no passkey id, `enrollCode:false`); lowering ends the session (`bye replaced`, `endedSession:true`); reconnecting with the resume ticket opens nothing; not offered (preference passkey, a peer that is not the owner's, a passkey ceiling) the same message gets `bye{protocol}`; a preference above the ceiling is refused by the service |
| **E2E `admin-unlock-real-service-e2e.mjs`**: scratch PPM + the real core + real Chrome, desktop and phone | 10 checks: Settings row switches the real core through PPM's route; one tap on the service's own page signs in, names the device, no Add a device; back to passkey through PPM ends the real session and Try again offers the scan; PPM's refusals against the real service |

The developer-mode core answers only `admin-unlock` and passkey commands on its control pipe, not `hello` and `status`, so the last run puts a small proxy in front of PPM: it answers `hello` and `status` (the setting it reports is the real core's last answer) and passes `admin-unlock` to the real core.

The tool-card coverage test named in the task does not exist on this release tree; both tools have lines of their own, tested through `ppmToolSummary` and `ppmToolHasOwnLine`.

The Mac-side browser e2e used scratch builds with `console-host-test-pipes` (never installed) of the same Rust code. The stage carries the plain build.

## Not covered

- Undo is covered by DOM tests (press, PUT body with `expect`, confirm, refusal, not drawn outside the Assistant's chat), not by a browser run of a chat card.
- The framed Unlock against the real core: dev mode sends `frame-ancestors https:`, so an http PPM page cannot frame it. The framed path is covered against the stand-in; the real core is covered top-level.
- `frame-ancestors` from the installed service is phase 2's; its effect here is only the "cannot be framed" fallback.
- The service's viewer page for `update.ps1 -Ui` is not built here (phase 2 owns `vite.console-host.config.ts`; I used an untracked copy for the e2e).
- S4 (other owner machines that run AI chats count as owner devices) is unresolved and needs a decision.
