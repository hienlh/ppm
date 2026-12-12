# Keeping ppm-rs in step with TypeScript PPM

ppm-rs follows `hienlh/ppm` `main` through `local/test` in `~/Projects/ppm`: main plus our own work, rebased onto main. This file records how far each half of ppm-rs has come, and every group of main commits that is ported or still open. `scripts/ts-main-drift.sh` reads the SHAs below.

## Synced

- `main_synced`: `bf4c50172` — origin/main 2026-12-11 (v0.27.1+). Every main commit up to here is ported, or listed under Open below with its batch (both tables).
- `local_test_synced`: `62d8b6e2b` — local/test rebased onto `677f457df` (2026-12-09; previous tip kept as `backup/local-test-20261209-prerebase` = `378c46f64`).
- `web_base`: `ts-web` at `514cf1c2` (TS-Ref `62d8b6e2b`). It holds the TS web UI as TS has it; `p89-ts-sync` merged it at `5cffe229`. This web may reach `main` only after Batch 1a: see `plans/261209-ppm89-route-gate.md`.
- Server reference: TS `76b70b9d1` (local/test 2026-12-02, which contains main up to `18a54bb24`, v0.27.0-beta.2) for most families. A few families are still at `b22b8718`; see the coverage docs.

## Known reds in the paired gate until local/test catches up

Batch S (`p89-s`, merged into `de7258c3`) ports TS work that is on main (`400dbbd78` … `1824e9b41`, inside `main_synced`) but not on local/test `62d8b6e2b`, which `p1` and `run-p89-feature-intros.sh` pin as their TS reference. Until local/test is rebased past `1824e9b41`, the merger's gate shows **13 known reds** on any tree that contains S:

- `run-p89-feature-intros.sh`: 6 of 81 fail (75 pass).
- `p1`: 7 of 75 fail (68 pass): `GET /api/feature-intros` twice, `GET /api/settings/ai` twice, `PUT /api/settings/ai` three times.
- `p1`, from K (`dd2cc8ac`, ppm/89): p1 now passes 67 of 75; the new red is `GET /api/upgrade`. ppm-rs answers `devBuild: null` as TS main does since 9bf9e26b5; the pin predates it. With `PPM_TS_REF=bf4c50172` it passes, but `GET /api/project/contract/specs` fails instead (Spec mode is local/test only), so the pin stays (PM, 2026-12-12).

Every differing field is the `open-for-user-2026-12` intro (in `pending`, `newInSettings`, `newInSettingsAnswers`) or `ai.ppm_tools.open_for_user`, or a list length or position that follows from them. Any other difference in these two suites is a real red.

How this was shown on `de7258c3` (2026-12-11, logs in `~/.cache/ppm-merger/p112s/`):

1. Main `466b24a8` (no S) against the same pin: p89-intros 81/81, p1 75/75.
2. `de7258c3` against the pin, with p1 printing both bodies on a failure: only the fields above differ.
3. `de7258c3` with `PPM_TS_REF=bf4c50172` (origin/main): every `open_for_user` field matches. What still differs is either local/test's own work, which ppm-rs carries (the `ppm-memory-2026-11` and `editor-gutter-changes-2026-11` intros, `memory_*` in `ai.ppm_tools`, `ui_prefs.gutterChanges`, Smart and Remembered approvals settled without a question, the spec routes), or open groups not yet ported (P: `next-message-suggestions-2026-12` and `ai.next_message_suggestions`; K: `devBuild` in `GET /api/upgrade`).

Cherry-picking S's TS commits onto `62d8b6e2b` conflicts at `400dbbd78` (7 files), so there is no local reference with S until the next local/test rebase. When local/test moves past `1824e9b41`, move both pins to it and delete this section.

## How a sync runs

1. **TS**: rebase local/test onto origin/main (kit in `~/.local/share/ppm-rebase/runs/<date>/`, brief in `BRIEF.md`). Check suites against a clean main baseline, then switch.
2. **Web**: `scripts/ts-web-vendor.sh ~/Projects/ppm <new local/test>`, then `git merge ts-web`.
   - The vendor commit is built in a private index. The merge is three-way against the TS web last recorded, so ppm-rs's own web edits survive.
   - Then run `bun run build:web` and `tsc --noEmit`. tsc must show no errors beyond the 11 that 858fc9a0 already had, which are type-only imports of server files.
   - `ts-web-vendor.sh` prints any `package.json` / `bun.lock` change. Carry those over by hand.
3. **Routes**: `python3 -I scripts/api-drift.py --ts ~/Projects/ppm --ref <old> --target <new>`.
   - It lists TS routes and WS message types added since `<old>`, each marked found or missing in `ppm-server/src`.
   - Every `missing` row becomes a ticket or joins one in the table below.
   - `--all` checks every route. Its `missing` rows include false ones: routes Rust builds with `format!` from a constant.
4. **Server**: port each open group by behaviour, with paired contract tests against the new TS ref, and move the paired runners' `PPM_TS_REF` to it.
5. **Record**: update the SHAs above and the table below in the same change.

`scripts/ts-main-drift.sh [--prs]` lists what main gained since `main_synced`.
- One row per merge, compared by patch-id, so our own PRs that main merges again under new SHAs count as "already in local/test".
- Flags: migrations (MIG), new routes (ROUTE), socket changes (WS), MCP tool lists (TOOLS: a new tool needs its card) and Console Host (CH).

## TS migration numbers do not apply here

ppm-rs keeps its own schema:
- `storage.rs` has `SCHEMA_VERSION` and idempotent DDL (`CREATE TABLE IF NOT EXISTS`, column adds), re-run whenever `user_version` is lower. The DB is snapshotted first.
- The importer (`import/*.rs`) reads TS tables by name and never reads TS's `user_version`.

So TS clashes such as local 84-86 under main's 87-88, or the feed moving to 91 on main, never reach ppm-rs. A TS migration is ported as tables or columns in `storage.rs` plus a `SCHEMA_VERSION` bump. Example: main's 89 `install_milestones` becomes version 4.

## Open groups (main `5fff6a34d..677f457df`, plus the server gap `18a54bb24..5fff6a34d`)

| Group | Main commits | What it is | Missing in ppm-rs | Batch | Status |
|---|---|---|---|---|---|
| A | ppm/162: 0ce7177bc, 2c1fe1d10, 89b842c3e, 508c725fd, 64efdba60, 69097dbc5 | New install asks nothing about new features; an upgrade answers on one screen; no familiarity question; the Cloudflare question only while a tunnel runs; migration 89 `install_milestones` | — (`voice-replies-2026-12` intro waits for H) | 1a | ported (`p89-1a-intros`; paired `run-p89-feature-intros.sh`) |
| B | ppm/170: 9594d6847, 1fdb15101, 791976de7 | The Assistant's Telegram bot takes documents and reads the sent file with no card | server only | 1b | ported (`p89-1b`; the read grant is in `assistant/sent_file_grants.rs`) |
| C | ppm/171: f5b0bc1c2, 5be4b1810; 9adc07422 | A card's files go to Telegram as a group, audio plays in place; the card desk lists held cards | server only | 1b | ported (`p89-1b`) for card files and the desk; card photos (`assistant-telegram-card-photos.ts`) were never ported to ppm-rs and stay out |
| D | ppm/167 (21 commits, 1db13b669..55874137c) | Deferred and withdrawn cards: a manager chat never stands still on a card | `GET /api/sessions-collab/deferred`; withdrawal and overdue logic in the chat socket | 2 | open |
| E | ppm/175: 3d73c58b6, 39d72fb17 | Remote Desktop waits out a secure screen | server (Windows) | 1d | ported (`p89-1c`) |
| F | ppm/173 | Touch viewer chosen by input | web only, comes with the web sync | web | in `ts-web` `514cf1c2` |
| G | ppm/109 (~150 commits), ppm/176, ppm/177 | Console Host (Windows service, relay, viewer) | `PUT /api/console-host/files`, `ws/console-host-relay`, the relay and the service; `build:console-host-ui` | 4 (last, Opus) | **later**, not skipped; its Assistant bullet on the Remote Desktop link (f04c72f11) waits with it, so `tests/contracts/instructions-golden/gen.ts` drops that bullet until then |
| H | ppm/161, 179, 180 (~30 commits) | Voice replies: sherpa-onnx TTS, Listen / Auto-listen, streamed sentences, Telegram voice | `/api/speech/tts/{status,install,uninstall,preview}`, `/api/speech/voice-reply-settings` (GET/PUT), `/api/speech/voice-replies` (GET, `/speak`, `/stream/:id`) | 3 | open |
| small | a0f3b7b19, 2f5e290b0, 8f8f74782, f79a204d9 | session-review sees a file a shell command moves into place on Linux; Assistant Web Browser wording; the tour counts a chat once its provider resolves | server | 1c | already in ppm-rs: `filesystem_now` in `basic/file_changes/shell.rs` (0abad62c), the wording in `settings_refused.rs` (266bb849, same text as 62d8b6e2b), the tour fix in `src/web` from `ts-web` |

## Open groups (main `677f457df..bf4c50172`, 139 commits without merges)

| Group | Main commits | What it is | Missing in ppm-rs | Batch | Status |
|---|---|---|---|---|---|
| C2 | 1aad36382 | Ogg, FLAC and WAV card files go to Telegram as documents | server | 1e | ported (`p89-1e`) |
| N | 5884e0be4, 8e4d7e556 | One PPM per database (OS-held start and supervisor locks); each Telegram update read once | server | 1e | ported (`p89-1e`; ppm-rs lock files are named after `ppm-rs.db`, so they never meet PPM 0.27's) |
| W | 04e64dcd1, 1161b27fc, f775996d3, 1f1b0d8a2, 10f0a9444 | A turn the Claude CLI opened itself survives a rebuild and is never released unannounced | server | 1e | ported (`p89-1e`); the TS crash retry has no ppm-rs counterpart (N/A) |
| Q | 091232d52, 6c1c26157, 493c42e88 | Memory guard sees heavy commands behind quoting, node options, PowerShell and cmd | server | 1e | ported (`p89-1e`) |
| R | fc46cd25a, 163abea38; f383e6933, 282c6f4bd, 9ccf1c173; f42301c59; 54bc0676b; 4ad753328; abf544a78; 660091e6e, 1ce028310 | Git "not a repository" is a 409; schedule runs keep their turn; tasks read "the user" as `me`; agy rules from every folder; native app log names; `report_to_assistant` takes `draft`/`supersedes` as strings; cards stay when their task closes | the browser halves (git 409 stop-polling, schedule run links, the card's closed line in PPM) | 1e | ported (`p89-1e`) server side; 282c6f4bd and 4ad753328 were already in ppm-rs; 9ccf1c173 and the browser halves come with the web sync; a prompt schedule's own run (not a session schedule) does not record its turn yet |
| T | 15 commits, b39b1f736 … ec41453b2, 246b1d2af, ec0080af9, d316a5bec | A chat's permission mode takes effect at once, mid-turn | Claude, Codex, socket | T | ported (`p89-t`, `chat/live_mode.rs`); Codex needs no respawn here: every Codex turn already opens its own app-server, so the continue's resumes the thread in the new mode's MCP setup |
| S | ~16 commits, 400dbbd78 … 1824e9b41 | `open_for_user`; a manager's card opens the chat doing the work; replies in the user's language | new tool (needs its card), new feature intro | S | ported (`p89-s`: `assistant/open_for_user.rs`, `assistant/card_open_chat.rs`, the language rule in `assistant/persona.rs`; the web halves and the tool's card from TS as is). A device lives in memory only, as in TS; a tab is reached through `/ws/global?clientId=`, its token checked when the request is sent and when the answer comes back |
| V | 6 commits, 69d9b19fd … db55614c5 | PPM Tasks tells the manager when a wake goes unanswered, a turn fails or a memory wait drags | server | V0, then V1 | V0 ported (`p89-v0`): the handed-off work checker these commits build on (TS 69d9b19fd^ `ppm-tasks/child-check/`, `checker-card-ok.ts`, the checker half of `wakeManager`). V1 ported (`p89-v1`): chat alerts (`child_check/chat_alerts.rs`, `wake_debts.rs`, `chat_target.rs`, `teller.rs`) for failed turns, memory waits past 30 min and wakes no turn answers in 5 min; `Lifecycle::Woken` from the memory guard's wake and a background task's end; the Assistant's memory-wait news (`assistant/memory_wait_news.rs`, its own heading in the wake entry); the `waiting_memory` state (stored as `running`); the "Working for another chat (PPM):" shared-context entry. Not ported: the e2e `wake-debt-real-cli-e2e.ts` (real Claude CLI), covered here by unit tests on the runner. Follow-up: `codex_location` reads every rollout header on a miss; give it the header index `codex-rollout-index.ts` keeps (V0 review nit 1). |
| P | 6 commits, 9c73a70ca … 061d92ede | Suggested next messages on the composer and Telegram | server + web | after 1e, one batch each | ported (`p89-p`: `ppm-server/src/suggestions/` for the service, its rules and the one-shot targets; `assistant/telegram/suggestion_button.rs` + `suggestion_parts.rs`; `/api/settings/next-message-suggestions`; intro `next-message-suggestions-2026-12`; the web from TS as is, replacing the local `prompt_suggestion` composer chip). No migration: the daily budget is a file, `<home>/next-message-suggestions/budget.json`. The TS e2e (ddb0bdbf3) is not ported; the Rust unit tests and `tests/web/next-message-suggestion*` cover it |
| J | a08156509, c0b73a8ec, 71f66327a, d7789e8a0 | Telegram "Bring the card down here" / "Go to the card's message"; the user's reply shown above the manager's answer | server | after 1e, one batch each | ported (`p89-j`). J1 (d7789e8a0): reply rounds in `answer_json.followUps` (`card_store.rs`, `card_followup.rs`, the tracker's `Waiting`/`Dropped` effects, `card_followup_rounds_tests.rs`), the reply quoted above the answer on Telegram (`followup_format.rs`), the web thread from TS as is; `FollowupResult.to_value` leaves out `clientMessageId` so the recorded golden traces still match. J2 (71f66327a's quote was replaced by c0b73a8ec + a08156509, so only their end state is ported): `card_move.rs`, the desk's move lock and `moved_message` (`cards_desk.rs`), replies to an old message rerouted in `inbound.rs`, refs `movedFrom`/`media` with their own caps (`card_relay.rs`), `copy_messages` on the client. Card photos are not ported in ppm-rs, so only a card's files follow it. `delete_message` still fails on "message to delete not found" for every caller but the move, which counts it as deleted as TS does everywhere. The bridge-level e2e (`assistant-telegram-card-desk-bridge.test.ts`) is covered by the desk and relay unit tests. |
| O | 5e91518f6 (Rewind), b81a365bf, 6c1af229f, web parts | Rewind code to a message; the context meter reads the last call; long approval cards stay answerable | server + web | after 1e; Rewind in a batch of its own | O1 (Rewind, 5e91518f6) ported (`p89-o1`): the web (`rewind-code-button.tsx`, `rewindFrom`, the button in `message-user-bubble.tsx`) came with local/test and is byte-identical to TS; the server's `revert-turn` (`basic/file_changes.rs`) already takes the calls of several turns. Only its test was missing, now `tests/web/rewind-code-button.test.tsx`. O2 (b81a365bf, the context meter reads the last call's context) was already ported: `chat/context_meter.rs` takes the last top-level call's input side over `contextWindowOf`'s window, with a test that a summed `modelUsage` cannot push it to 100%. O3 (6c1af229f, long approval cards stay answerable) ported (`p89-o23`): `approval-card-long-content.tsx` (`ApprovalActions` sticky buttons, `CappedBlock`) and the six cards from TS by three-way merge; in `approval-card.tsx` the local deny-with-instructions form, the chat/project scope buttons and the remember control sit inside `ApprovalActions`. Unit test `tests/web/approval-card-long-content.test.tsx`; the TS e2e `long-approval-card-scroll-e2e.mjs` is not ported |
| I/U | ~21 commits, c4ae2e7c0 … 339c7e7e5 | The Assistant as a right side panel (Ctrl+J); card files open in an editor tab | maybe a card-file read route | web | open |
| M | 66df9ffcb, 57845a8ce, cd8225591, a6c5708be | Remote Desktop viewer in a separate window; controls never cover the remote screen | web | web | open |
| pin, recent | 14c6f0e7a, 0e2161e92; ded6733d1 | Pinned tabs; recent projects | web | web | ported (`p89-pin-rd`, first commit). The code was already here: the web of all three came with the React UI copied in 0676ed50 (each file equals TS 14c6f0e7a, 0e2161e92 or ded6733d1, or bf4c50172 where later TS work touched it), and `PUT /api/settings/ui-prefs` (`api.rs` `prefs`) already keeps the newest `recentOpen` time per project. Only the tests were missing: the Rust test `ui_prefs_tests::recent_open_keeps_every_devices_newest_open_time` (TS `settings-routes.test.ts`'s case) and, from TS bf4c50172 as is, `tests/web/tab-pins.test.ts` (pin order, bulk closes skip pinned tabs, a pin in a floating window is saved), `project-recent-refresh.test.ts`, `command-registry.test.ts` and `command-palette-built-in-items.test.tsx`; in the last, the PPM Assistant row has no `Ctrl+J` until I/U ports the `open-assistant` key |
| X | f7f0f1165, 4bb800fbf, e59f523df, 9c483d85a, ba4b58144, bbf60140a, 063bb6556, 551e3334b | Windows installer and autostart fixes | to be compared with ppm-rs's own installer (read only, ppm/95) | after 1e | open |
| K | 9bf9e26b5 … 43ee09b2b (7 commits) | Dev upgrade channel: `ppm upgrade --from-local <checkout>` and `--rollback [version]` | CLI, `/api/upgrade` `devBuild`, the version chip | K | ported (`p89-k`, full port, card 858a9600): `ops/dev_build.rs` builds a ppm-rs checkout (`bun install --frozen-lockfile` only when `node_modules` is missing, `cargo build --release -p ppm-server -p ppm-walk`, `bun run build:web`, `bun scripts/npm-packages.ts` into `<home>/dev-builds/ppm-dev-<commit>-<ms>`), records the release to return to in `<home>/dev-channel.json` (written and fsynced before anything is swapped), swaps `app/` and then `ppm`, `ppm-walk` and `web/` into the running binary's platform package (`swap_binary_and_web`, the release updater's own swap) and writes `dev-build.json` beside the binary last. A failed swap puts back every `.old` first, then the record as it was (removed when this install made it). `--rollback` reinstalls `@hienlh/ppm@<version>` with the install's own npm or bun plus `--force`, checks the platform package is that version with no marker, then removes the record; when a dev build migrated the database past the release it says so (and that the schema is not lowered; `ppm restore --list`). One command at a time (`dev-builds/.lock`); two builds kept. The web (`src/shared/dev-build.ts`, `dev-build-note.tsx`, the version chip) from TS as is. No migration. Differences from TS: npm and bun global installs both (TS: bun only), found from the running binary, not `$BUN_INSTALL`; a binary under `~/.local/share/ppm-rs-release/` (or `$XDG_DATA_HOME/ppm-rs-release/`) is refused after following every symlink (`current`), so the live deploy (rs-launch, `switch-release.sh`) is never touched; the marker is never written into the checkout (TS writes it there to pack); a checkout must be ppm-rs (a TS checkout has no `ppm-server/Cargo.toml`); the main package and its Agent SDK stay the release's, and a different SDK pin is noted; the release's schema is the one the release binary that ran the first `--from-local` knows (`storage::SCHEMA_VERSION`), so `--rollback <other version>` can only say it cannot tell. User-facing account: `docs/dev-channel.md` (memory needed by the release build, the crash windows, and an ordinary upgrade dropping the record). Not ported: the Bun-on-Windows refusal (no bun runtime here; Windows installs are refused anyway), `release.sh`'s marker check (group Y). p1's pin stays `62d8b6e2b` with `GET /api/upgrade` a known red (see Known reds): move it only once TS local/test is rebased onto a main that has K (9bf9e26b5…43ee09b2b); no TS branch has both K and Spec mode before that (PM, 2026-12-12). Untested against a real package manager: whether `npm install -g --force` of the same version rewrites the platform package (the marker check catches it if not) |
| Y | c2dba1ce8, b9c636468, 998a049b5, 1a9b7f691, c12b04fd4 | `release.sh` | TS release only | — | skipped |
| L | 9 commits | Console Host | joins G | 4 | later |
| chore | b3e94580d, ef56681af, f7ec69f7e, 2d3f5821f | changelog, tests | — | — | skipped |

## Deliberate differences from TS

A sync must keep these; a three-way merge of `ts-web` can bring the TS value back when TS edits the same line.

| Where | ppm-rs | TS | Why | Ticket |
|---|---|---|---|---|
| `src/shared/web-browser-settings.ts` `AUTO_FPS_CAP` | 60 | 30 (b22b8718) | Auto pacing may reach 60 fps on a connection that carries it | ppm/90 (`p90-browser-input`) |
| `bootstrap/intros.json` | no `voice-replies-2026-12` entry | has it | Voice replies are not ported; asking about them would turn on nothing | ppm/89 Batch 3 adds it |
| `ai.chat_memory_max_gb`, `src/shared/memory-guard.ts` `chatMemoryMaxGB`, the "Memory cap per chat" field in `memory-guard-settings.tsx` | a per-chat memory cap on Linux (16 GB) | none | One chat's test run could take the whole machine; see `docs/deviations.md` | ppm/107 (`p107-chat-mem-cap`) |
| `suggestions/service.rs` `run_one_shot` | a one-shot cut off by a newer message or a turn start is not charged to the daily budget | charged with the usage the aborted call reported | The CLI's usage arrives only with its answer; an aborted call has none to charge | ppm/89 P |
| `suggestions/live.rs` `CodexOneShot` | every Codex one-shot failure is `PROVIDER_ERROR` | `NO_ACCOUNT` / `RATE_LIMITED` / `TIMEOUT` classified | `codex::extension_completion_with_cli` returns a plain string; only the Claude path carries `retry::Failure`. The effect: a Codex rate limit is not benched for 10 minutes | ppm/89 P |
| `ai.next_message_suggestions.claude_native` with a direct CLI | turning it on or off replaces a kept Claude CLI at its next turn | the kept CLI stays | ppm-rs passes `promptSuggestions` in the `initialize` request, which is part of the warm CLI's digest | ppm/89 P |
| `hasBackgroundWork` in the suggestion gate | running tasks, or a background shell not stopped | also `backgroundToolUseIds` | ppm-rs keeps no separate set of background tool ids; a background Bash shows as a shell | ppm/89 P |
| Telegram suggestion button | also under an answer that arrived whole (nothing streamed) | only under a streamed answer | The mirror writes a whole answer through a renderer of its own; it is the same answer to the person reading it | ppm/89 P |
| `suggestions/service.rs` `turn_ended`, the chat's provider | read from `live_state().provider_id`; with no live handle it is empty, so a Claude chat with `claude_native` on falls back to a charged one-shot | the turn-end event's `providerId` | `Lifecycle::TurnEnded` carries no provider id; a turn end with no live handle is rare | ppm/89 P |
| `suggestions/service.rs` `turn_ended`, who opened the turn | `TurnEnded.origin`; a turn with no message of its own (a CLI continuation) is `NotAPerson` and gets no suggestion | `liveState().turnOrigin`, which may still suggest | Stricter on purpose: nobody typed, so nobody waits for a next message | ppm/89 P |
| `assistant/card_ok.rs` `card_ok_shown`, the `okOffered` of `GET /api/assistant/cards*` and the Telegram card buttons | no `okOffered` (no OK, no choice buttons) on a `needs_decision`/`urgent` card without a `sessionId` | offered whenever the card fits and hides nothing | Every press on such a card is refused with 400 "This card has no manager chat" in both (`answer_by_press` / `answerByPress` check `replies_to_manager` first), so the OK TS offers can only fail; anh pressed it on the handed-off work checker's card and had to Dismiss. Contracts: `p8-assistant` leaves `okOffered` out for cards with no `sessionId`, `p8-telegram-bridge` seeds its cards with a manager `session_id`, and `press-cards.golden.json` card k4 has none | ppm/121 (`fix/ppm121-ok-needs-manager-chat`) |
| `GET /api/speech/tts/status` and the other voice-reply routes | `speech/tts_stub.rs`: `supported: false`, writes answer 501 | the real engine | Same: the UI shows "Not available" instead of failing on HTML | ppm/89 Batch 3 replaces it |

## Follow-ups from reviews

- V1 (cd406d0f): the suggestion and wake listeners read `ports::Lifecycle` from a `broadcast(512)`; on `Lagged` a `TurnEnded` can be lost, which for the wake tracker reads as an unanswered wake.
- V1: `post_card` still writes its card row with a manual `INSERT` instead of the card store's writer.
- V1: `background_end_detail` decodes with `from_utf16_lossy`, so a lone surrogate becomes U+FFFD in the detail line.
- J (ba3a8bfe): `FollowupResult.to_value` leaves out `clientMessageId` only so the recorded golden traces still match; re-record them and put it back.
- J: the desk's `moved_to` map (old message → new, 1000 kept) lives in memory. After a restart a reply to a card's old message is no longer rewritten to the message the card moved to: it is handled as a reply to the old message itself, which still reaches the card through the card's stored `movedFrom` ref, unless the move dropped that ref (`drop_ref`, once the old message was deleted).
- J: a desk press waits up to 3 s (`MOVE_TOAST_WAIT_MS`) for the move before answering the button, as TS does.
- P (0818fb21): a `Lagged` on the lifecycle bus can lose a `turn_started`/`user_message`, so a suggestion is not withdrawn; the web clears it by phase and a Telegram press checks running and turn id, so only the display is affected.
- P: after a Codex rename, the native-suggestion timer clears `awaiting_native` under the old id, leaving the new id's entry until the next withdraw. TS has the same bug.
- P: `mirror.rs` `TurnEnded` builds a `renderer()` (with `check_trust`/`answer_turn`) even when there is neither final text nor footer, then skips it. Harmless, wasted work.

## Known gaps shared with TS

Found by the 1b security review (084e8298). Each fails closed or needs a caller that does not exist yet; fix them in TS first, then port.

- `is_stored_telegram_file_path` (`assistant/telegram/documents.rs`) is a name check only. A composer upload named `tg-x.pdf` is stored as `0123abcd-tg-x.pdf` and passes it. Today every path that reaches `SentFileGrants::grant` comes from `fetch_document`, and card replies with files refuse any actor that is not `telegram`. A new caller must not trust the name alone.
- A read grant is taken back only when `chat.submit` errors. A message accepted as queued and later withdrawn (`drop_withdrawn`) or dropped with its chat keeps its grant in that one session until restart. TS `assistant-sent-file-grants.ts` does the same.
- TS `forSessions` also looks up `sessionIdAliases`; ppm-rs relies on `SentFileGrants::migrated` moving the grant at each Codex rename. A grant left under an old id would only make the read ask again.
