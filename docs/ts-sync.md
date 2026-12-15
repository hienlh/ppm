# Keeping ppm-rs in step with TypeScript PPM

ppm-rs follows `hienlh/ppm` `main` through `local/test` in `~/Projects/ppm`: main plus our own work, rebased onto main. This file records how far each half of ppm-rs has come, and every group of main commits that is ported or still open. `scripts/ts-main-drift.sh` reads the SHAs below.

## Synced

- `main_synced`: `677f457df` — origin/main 2026-12-07 (v0.27.0-beta.4). Every main commit up to here is ported, or listed under Open below with its batch.
- `local_test_synced`: `62d8b6e2b` — local/test rebased onto `677f457df` (2026-12-09; previous tip kept as `backup/local-test-20261209-prerebase` = `378c46f64`).
- `web_base`: `ts-web` at `514cf1c2` (TS-Ref `62d8b6e2b`). It holds the TS web UI as TS has it; `p89-ts-sync` merged it at `5cffe229`. This web may reach `main` only after Batch 1a: see `plans/261209-ppm89-route-gate.md`.
- `web_main_synced`: `2f33397f9` — TS main 2026-12-11 (ppm/260), taken on `rust-port/beta2-web` (ppm/261). Taken as main's own change `677f457df..2f33397f9` on the vendored paths, cherry-picked three-way onto ppm-rs's web (branch `ts-web-main`), **not** as a `ts-web` vendor of main: main has none of local/test's own screens (journal, specs, memory, chat queue, bookmarks, side questions, worktree chip), and a straight vendor of main deletes all 82 of their files. Until local/test is rebased past `2f33397f9`, the next web sync repeats this: base = ppm-rs's tree with the vendored paths at the last `web_main_synced`, theirs = the same at the new main.
- Server reference: TS `76b70b9d1` (local/test 2026-12-02, which contains main up to `18a54bb24`, v0.27.0-beta.2) for most families. A few families are still at `b22b8718`; see the coverage docs.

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
| E | ppm/175: 3d73c58b6, 39d72fb17 | Remote Desktop waits out a secure screen | — | 1d | ported (`remote_desktop/secure_screen.rs`, `7d0d7c453`, `a44945688`) |
| F | ppm/173 | Touch viewer chosen by input | web only, comes with the web sync | web | in `ts-web` `514cf1c2` |
| G | ppm/109 (~150 commits), ppm/176, ppm/177 | Console Host (Windows service, relay, viewer) | `PUT /api/console-host/files`, `ws/console-host-relay`, the relay and the service; `build:console-host-ui` | 4 (last, Opus) | PPM side **ported** (ppm/275, 14/12/2026): control pipe (`status`, `off`, CLI), `/ws/console-host-relay`, `PUT /files`, `copied-files`, `restart-machine` (`ops/console_host*.rs`); Rust PPM drives a service installed by 0.27. Still out: shipping the service and `build:console-host-ui` in the Windows package (ppm/285 P5), `stage-ui`/`stage-core` (TS never calls them), taking the session back from RDP (ppm/204) |
| H | ppm/161, 179, 180 (~30 commits) | Voice replies: sherpa-onnx TTS, Listen / Auto-listen, streamed sentences, Telegram voice | `/api/speech/tts/{status,install,uninstall,preview}`, `/api/speech/voice-reply-settings` (GET/PUT), `/api/speech/voice-replies` (GET, `/speak`, `/stream/:id`) | 3 | open |
| small | a0f3b7b19, 2f5e290b0, 8f8f74782, f79a204d9 | session-review sees a file a shell command moves into place on Linux; Assistant Web Browser wording; the tour counts a chat once its provider resolves | server | 1c | already in ppm-rs: `filesystem_now` in `basic/file_changes/shell.rs` (0abad62c), the wording in `settings_refused.rs` (266bb849, same text as 62d8b6e2b), the tour fix in `src/web` from `ts-web` |

## Deliberate differences from TS

A sync must keep these; a three-way merge of `ts-web` can bring the TS value back when TS edits the same line.

| Where | ppm-rs | TS | Why | Ticket |
|---|---|---|---|---|
| `src/shared/web-browser-settings.ts` `AUTO_FPS_CAP` | 60 | 30 (b22b8718) | Auto pacing may reach 60 fps on a connection that carries it | ppm/90 (`p90-browser-input`) |
| `bootstrap/intros.json` | no `voice-replies-2026-12` entry | has it | Voice replies are not ported; asking about them would turn on nothing | ppm/89 Batch 3 adds it |
| `ai.chat_memory_max_gb`, `src/shared/memory-guard.ts` `chatMemoryMaxGB`, the "Memory cap per chat" field in `memory-guard-settings.tsx` | a per-chat memory cap on Linux (16 GB) | none | One chat's test run could take the whole machine; see `docs/deviations.md` | ppm/107 (`p107-chat-mem-cap`) |
| `bootstrap/intros.json` | no `next-message-suggestions-2026-12` entry | has it | Next-message suggestions (a Haiku call per answer, `suggestion_feedback`) are not ported; the composer shows Claude Code's own `prompt_suggestion` through the same ghost text and phone chip instead (`chat-tab.tsx`, `CLAUDE_PROMPT_SUGGESTION_ID`) | — |
| `src/web/components/chat/message-input.tsx`, `use-chat.ts` | the chat queue (`queue_take_back`, `queue_send_now`, Ctrl+Enter = send now) and local/test's approval card (Allow for this chat, Deny with a message) | main's follow-up priority picker and plain Deny | local/test's screens, kept over main's in the three-way web merge | ppm/261 |
| Codex effort levels (`codex_catalog::model_row`, `fit_effort`; `nearestSupportedEffort` in `model-thinking-selector-helpers.ts`) | each Codex model offers only the levels its `supportedReasoningEfforts` names; a saved level it lacks is shown and sent as the nearest one it takes | all five levels for every Codex model, sent as saved | TS offers Max on gpt-5.5, which the model cannot use | ppm/261 |
| `GET /api/speech/tts/status` and the other voice-reply routes | `speech/tts_stub.rs`: `supported: false`, writes answer 501 | the real engine | Same: the UI shows "Not available" instead of failing on HTML | ppm/89 Batch 3 replaces it |
| The run scorecard: `learn/` (`run_outcomes`, schema 6), `/api/learn/*`, `/api/settings/learn`, `run_outcome` / `runOutcome`, `src/shared/run-outcome.ts`, `run-outcome-line.tsx`, the Learning window (`src/web/components/learning/`, window kind and tab type `learning`, rail, drawer and palette entries) | every chat turn graded clean / rough / failed / stopped; a line under a rough or failed last turn; the Learning window | none | ppm/154 phase A, built for ppm-rs only (design decision 6). A `ts-web` merge must keep the `learning` entries in the window and tab registries, the palette, the rail and the drawer, and the `runOutcome` handling in `use-chat.ts`; TS will not get them | ppm/154 A (`feat/p154a-scorecard`) |
| Lessons: `learn/{runner,turn_text,triggers,cards,adopt,lint,reflect,items,schema}.rs` (schema 7), `org/rules/learned.rs`, the `lesson` card (`lesson-card.tsx`), `src/shared/learn-items.ts`, `src/web/lib/learn-api.ts`, the Learning window's Proposals / Learned / Settings tabs (`learning-lessons.tsx`), Learn from this turn in `chat-more-menu.tsx`, the digest's `learning` line, the `learning-2026-12` intro and `learn_reflector` in `feature-intros.ts` | lessons proposed after rough runs, kept on Save into memory or (behind a rules change card) rules | none | ppm/154 phase B, ppm-rs only. A `ts-web` merge must keep the `lesson` case in `assistant-card.tsx`, the `learning` field in `digest-card.tsx`, `onLearnFromTurn` in the ··· menu and the intro entry; TS will not get them | ppm/154 B (`feat/p154b-lessons`) |
| Lesson effects: `learn/effects.rs` (schema 8: `learn_effects`, `run_outcomes.in_force_json`), the retire card (`retire-card.tsx`, a `lesson` card with `payload.retire`), the pick of a lesson to retire (`lesson-room.tsx`), effect lines and Measure now in `learning-lessons.tsx`, Telegram Remove / Keep / Lock | each lesson's measured effect, a card asking to remove one that seems to hurt or is never used, consolidation when a place is full | none | ppm/154 phase C, ppm-rs only. A `ts-web` merge must keep the `retire` branch of the `lesson` case in `assistant-card.tsx` and the `retire` field in `assistant-cards.ts`; TS will not get them | ppm/154 C (`feat/p154c-effects`) |
| Chat: Escape stops the running turn (`src/web/lib/chat-escape-stop.ts`, `escapeStopsTurn` device pref, Settings → General → Chat) | Escape in the composer or on the page stops the focused chat's turn; menus, pickers and the recording bar take Escape first; on by default | only the Stop button | Claude Code 2.1.346's `escapeStopsClaude`; web only, no server change | ppm/152 (`feat/p152-cc-new-look`) |
| Usage-limit banner in the composer (`usage-limit-banner.tsx`, `src/web/lib/usage-limit-banner.ts`) | from 75% of any window: "You've used N% of your weekly limit · resets …", View usage (opens the footer's usage menu), Switch to an account with room, × until that window resets (localStorage `ppm.usage-banner-dismissed`) | the footer rings only | Claude Code's usage notice; reads the same usage the rings read, no server change | ppm/152 |
| Quote selected text (`selection-quote-toolbar.tsx`, `src/web/lib/selection-quote.ts`) | selecting text in a message shows Quote (a Reply whose `quote` is the excerpt) and, in a started Claude chat, Ask on the side (a `/btw` draft); `resolveReplyMessage` also accepts an excerpt of the message | Reply quotes the whole message | Claude Code 2.1.346's "Quote Reply Text" / "Ask Side Question About Reply Text"; the `<ppm-reply-v1>` block is unchanged | ppm/152 |
| Compact tool rows (`tool-row.tsx`, `src/web/lib/tool-row.ts`, `compactToolRows` device pref) | MCP, Bash/PowerShell, WebFetch/WebSearch and Grep calls draw as one row with a status dot, the input behind "Request", the output's first 4 lines (3 on a phone), "N more lines" and "Open in tab" (a read-only editor tab, cut at 1,000,000 characters); PPM's own tools, Read and Edit keep their cards; the setting off brings the old card back | the bordered card, input and output hidden until opened | Claude Code 2.1.346's new look | ppm/152 |
| Find in chat (`chat-find-bar.tsx`, `src/web/lib/chat-find.ts`, keybinding `chat-find` = Mod+F, ··· → Find in chat) | finds text in the rendered transcript, marked with the CSS Custom Highlight API; Enter / Shift+Enter step, Escape closes; only when focus is in the chat or on the page | none (the browser's own find) | Claude Code 2.1.346's "Find in session". Messages not loaded yet are not searched (the bar offers Load earlier messages); searching them through `search-index-v3.db` would need a per-session route, left for later | ppm/152 |
| Bash as a terminal block (`bash-block.tsx`, `src/web/lib/shell-highlight.ts`) | every Bash/PowerShell call draws as a dot + "Bash" on a timeline and one rounded block: `$ command` (program names bold, wrapped) and the output under a rule, first 8 lines (6 on a phone), "N more lines", "Open in editor"; no setting (the user chose it as the only look); the old card code is kept, unreached | the bordered card | the look of Claude's desktop app. "Run in background" while a Claude chat's command runs: the ppm-rs-only client message `background_tool {toolUseId}` (`ppm-server/src/chat/background_tool.rs`) asks the live CLI (`Query.backgroundTasks(toolUseId)`) and answers the sender alone with `background_tool_result {backgrounded, error?}`; TS PPM has neither | ppm/152 |

## Known gaps shared with TS

Found by the 1b security review (084e8298). Each fails closed or needs a caller that does not exist yet; fix them in TS first, then port.

- `is_stored_telegram_file_path` (`assistant/telegram/documents.rs`) is a name check only. A composer upload named `tg-x.pdf` is stored as `0123abcd-tg-x.pdf` and passes it. Today every path that reaches `SentFileGrants::grant` comes from `fetch_document`, and card replies with files refuse any actor that is not `telegram`. A new caller must not trust the name alone.
- A read grant is taken back only when `chat.submit` errors. A message accepted as queued and later withdrawn (`drop_withdrawn`) or dropped with its chat keeps its grant in that one session until restart. TS `assistant-sent-file-grants.ts` does the same.
- TS `forSessions` also looks up `sessionIdAliases`; ppm-rs relies on `SentFileGrants::migrated` moving the grant at each Codex rename. A grant left under an old id would only make the read ask again.
