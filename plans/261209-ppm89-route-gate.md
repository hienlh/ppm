# Route gate for the web at 62d8b6e2b (ppm/89)

Rule from the manager: the new web may reach `main` or be deployed only once every route it calls exists in Rust, or the UI that calls it is hidden or blocked safely.

- Web: `p89-ts-sync` `5cffe229` merges `ts-web` `514cf1c2`, which is TS local/test `62d8b6e2b` (main `677f457df` plus our commits).
- Routes: `python3 -I scripts/api-drift.py --ts ~/Projects/ppm --ref b22b8718 --target 62d8b6e2b` finds 13 missing HTTP routes and 1 missing WS type. The same 14 are missing from `76b70b9d1`. Nothing else is missing.
- Behaviour: checked against scratch ppm-rs on 127.0.0.1:8341 (fresh home, release binary, this web) with these scripts:
  - `~/.local/share/ppm-rs-p89/smoke.mjs`: desktop and phone
  - `smoke-intro.mjs`: the fresh-install onboarding path
  - `smoke-voice.mjs`: voice messages switched on

Note: on ppm-rs an unknown **GET** `/api/...` answers the SPA's HTML with status 200, not a 404. `api.get` then fails to parse JSON and throws. Every "hidden by failure" row below depends on its caller catching that.

## Blocking: port in Batch 1a before the web goes to main or deploy

**Status (`p89-1a-intros`):** all four ported. `GET /api/speech/tts/status` and the other voice-reply routes now answer on purpose (`speech/tts_stub.rs`: `supported: false`, writes 501), so the voice UI no longer depends on its callers catching a parse failure. Paired: `tests/contracts/run-p89-feature-intros.sh` (TS 62d8b6e2b).

| Route / field | What the new web does without it (measured) | Port |
|---|---|---|
| `POST /api/feature-intros/answers` | "Save choices" on the "PPM has new features" screen fails with a red "Could not save your choices: Server error (HTTP 404)" and the screen stays (`smoke-intro-62d8b/3-after-features.png`). | 1a |
| `POST /api/feature-intros/skip` | "Later" on the same screen fails the same way (same client, no fallback). | 1a |
| `GET /api/feature-intros`: settle a new install | TS gives a fresh install its recommended answers on the first read (`settleNewInstall`). Rust leaves all 12 features pending (`isExistingUser: false`), so a new user who finishes or skips the tour gets the screen above. That is the route that fails. | 1a (with `install_milestones` = `SCHEMA_VERSION` 4) |
| `tunnelRunning` in `GET /api/named-tunnel/status` | Field missing, so the web asks the Cloudflare question on every fresh install, above the tour (`smoke-62d8/desktop-home.png`). The live web does the same today, so this is not a regression. With the field, the question waits until a tunnel runs. | 1a |

## Hidden by failure until ported: safe as they are, ported later

| Route | Why it is safe today | Port |
|---|---|---|
| `GET /api/sessions-collab/deferred` | `DeferredApprovalsBar` catches the error and renders nothing when it has no cards. Rust never creates a deferred card yet, so nothing is lost. | 2 |
| `GET /api/speech/tts/status` | `fetchTtsStatus()` throws, so `voiceEngineInstalled()` answers false: Listen stays hidden, and the Voice replies part of Settings → Voice Input renders nothing (`status === null`). Measured with voice messages on: no "Voice replies" block, no "Not available". | 3 |
| `GET`/`PUT /api/speech/voice-reply-settings`, `POST /api/speech/tts/{install,uninstall,preview}` | Only reachable from that Settings block, which is not rendered. | 3 |
| `GET /api/speech/voice-replies`, `POST …/speak`, `GET …/stream/:id` | Only reachable through Listen, Auto-listen or the reply store. Each chat open sends one GET, which fails and is caught (`voice-reply-store.ts`). | 3 |
| `PUT /api/console-host/files`, WS `/ws/console-host-relay` | Only the `relay` path renders them. Rust's console-host status answers `supported: false` off Windows and `service: "error"` on Windows, so `chooseConsoleHostPath` always picks `legacy` (the old Remote Desktop). | 4 (last, Opus) |

Optional hardening in 1a (small): answer `GET /api/speech/tts/status` with `supported: false, installed: false`, `GET /api/speech/voice-replies` with `{}`, and the four write routes with a JSON 501. The voice UI would then be blocked on purpose instead of by a JSON parse failure, and Settings would say "Not available" in place of an empty gap. Without it the UI is still hidden, because every caller catches the error.

## Not a route, still in 1a

- Group "small": `f79a204d9`, where the tour counts a chat once its provider resolves. Plus `a0f3b7b19`, `2f5e290b0` and `8f8f74782` (session-review and wording). Server only; no UI breaks without them.
- Groups B, C and E (1b, 1d): server only; the web calls no new route for them.
