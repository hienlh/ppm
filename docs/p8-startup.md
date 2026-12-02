# P8 startup: wake queue, watches, restart news and the morning digest in production

Branch `p8-startup-integration`, started from `4ff02ac7`. The services already existed with injected dependencies and unit tests (`wake.rs`, `watch.rs`, `restart_news.rs`, `digest.rs`); nothing started them. `ppm-server/src/assistant/startup.rs` builds the production dependencies and starts them in the order of `assistant-hub-startup.ts`: watch, restart news, wake queue, digest; `stop()` ends them in reverse. `main.rs` calls `assistant::startup::start` once, right after `card_followup::start`.

## What is wired

| Piece | Production dependency |
|---|---|
| Wake queue | `ChatControl` and the lifecycle bus from `telegram::ports`; clock; provider from the live chat, else `codex_sessions`, else `chat_sessions`; canonical id from `Chats::assistant_canonical`; quiet hours from the `assistant` settings row (`quiet_hours` + `timezone`, an unreadable row counts as quiet); wake-turn log in the `assistant_wake_turns` settings row; a message that finds the Assistant mid-turn ends its `send_to_session` wait through `Waits::incoming` |
| Watch service | `assistant_watches` over its own connection; title from `session_titles` then `chat_sessions`; bound Telegram chats from `assistant_telegram_bindings`; the push goes through `notifications::broadcast("done", …)` as `watch-push.ts` does |
| Restart news | this run is recorded in the `server_run_log` row at start with the supervisor's `PPM_START_REASON`/`PPM_START_DETAIL`/`PPM_START_REQUESTED_BY` and the `.server-stop.<pid>.json` note; news goes to the `assistant_restart_news` row (nothing on the first recorded run, nothing when `restart_news` is off); the source joins the queue with the main session and the manager chats |
| Digest | `RowState` over `assistant_digest_state`; the system clock; settings and timezone from the `assistant` row; managers from `manager_chats`; cards through `digest_cards`; the ask delivered with `open_for_delivery` + `submit`; re-armed when the settings-save bus reports a changed `digest` or `timezone` |
| Clean stop | SIGTERM and SIGINT write the stop into the run log (`noteServerStop`), stop the services and exit 0. SIGKILL, a power cut and a panic leave no stop, so the next start reads as a crash. Needs tokio's `signal` feature (the only `Cargo.toml` change; `Cargo.lock` is unchanged and the build is `--locked`) |

## The fixture

`tests/contracts/p8-startup.mjs`, run as `tests/contracts/run-on-private-ports.sh p8-startup` (ports 8383 Rust / 8385 TS, `bwrap --unshare-all`, scratch homes). `run-p1.sh` starts both servers, then runs the suite three times against the same databases:

| Boot | How it starts | Compared on both servers (times, pids and versions masked, key order ignored) |
|---|---|---|
| 1 | first start | one run in `server_run_log`; no restart news; the suite then seeds a digest time five minutes in the past (UTC), an armed watch and an old watch |
| 2 | `kill -TERM` of the two servers by their saved pids, restarted with `PPM_START_REASON=manual PPM_START_DETAIL=…` | two runs, the first with its stop (`SIGTERM`), the second `manual`; restart news holds one `manual` restart with `cleanStop: true`; the armed watch is `fired` / `interrupted` and the old one `expired`; the digest state row; the number of digest cards |
| 3 | `kill -KILL`, restarted with no reason | three runs, the second with no stop, the third a `crash`; the news holds both restarts |

Signals go only to the two fixture servers, by the pids `run-p1.sh` saved.

## Run record

| Item | Value |
|---|---|
| Binary | sha256 `de11a2217ce00cb75b7d2e730f8b4a12095f574648af077eaa84540db52e10a1`, built with `CARGO_TARGET_DIR=~/.cache/ppm-rs-p8-startup-target scripts/locked-cargo.sh build ~/.cache/ppm-rs-p8-startup-fixture` |
| Suite | `p8-startup.mjs` sha256 `da9cd32882f8…`, `run-p1.sh` `1027e4255d2a…`, `startup.rs` `49d8f86df3d2…` |
| Result | boot 1: 5 pass, boot 2: 10 pass, boot 3: 6 pass, 0 failures |
| Other suites on the same binary (the startup now runs in every server) | `basic-approvals` 57, `basic-chat-status` 42, `p8-tasks`, `p8-notify-manager`, `p8-settings-mcp`, `p9-guest`, `p8-assistant`, `p8-telegram`: exit 0, no failures. `p8-assistant` and `p8-telegram` need a `codex` on `PATH` for `run-p1.sh` to get past its `readlink` (this host has none): the run used a symlink to `tests/e2e/fixtures/replay-codex.py`, which the runner then replaces anyway |

## Gaps (all explicit in the code as `None`, a no-op or an error)

1. ~~`ChatControl::send_wake` is not implemented~~ Done on main: `send_wake` (`chat_control.rs`) sends `_watchTurn` with the wake context, and the turn runs as `TurnOrigin::Watch`. The paired watch suite (`p8-assistant-tools-watch.mjs`) runs a real report turn through it.
2. **Restart-news scans** are ported (`restart_scan.rs`: `interrupted-chats.ts`, `background-work-chats.ts`, `background-command-text.ts`, `task-output-file.ts`). `startup.rs` runs both scans on the previous run's window and gives the source `still_cut_off` and the task-output probe. Parity: `the_scans_match_the_pinned_reference` replays `tests/contracts/restart-scan-traces/cases.json` (four traces, 20 commands, 8 first-line cases) against goldens printed by the pinned TypeScript functions (`restart-scan-trace.ts`); boot 2 of the fixture seeds cut-off, continued, background, design, CLI, ended and unknown chats on both servers and compares the news. The reference's `session_metadata` (with `migrated_to`) is this build's `chat_sessions` plus the provider id tables `basic/sessions.rs` already reads (`PROVIDER_ID_MAPS`: `codex_sessions.thread_id`, `antigravity_sessions.acp_id`, `cursor_sessions.cli_id`), so the news names every renamed chat by the id it goes by now and the recheck reads the traces of every id it went by. Boot 2 also seeds an Antigravity and a Cursor chat renamed after their first turn (named by their new id on both servers), then makes every listed chat run again under its current id, sets a main session and quiet hours, and compares the rechecked row: every chat dropped, the restart still held.
3. **`on_turn_bound` is a no-op.** The digest cannot learn that an ask opened a turn; it needs the chat socket to publish a turn-bound event.
4. **The digest ask is plain text.** The reference adds the from-session block, provenance `morning_digest` and priority `later` (wait for a running manager turn), and the card-withdrawal reminder; the engine's `submit` has none of the three.
5. **Nothing calls `Digest::answer`.** A manager's `report_to_assistant` with kind `digest` has no Rust tool yet, so an asked digest can only finish at its deadline.
6. **Digest sections are `None`**: waiting tasks, resurfaced tasks, voice words learned, journal suggestions.
7. ~~Watches are created by nothing~~ The Assistant's `chat_watch`, `chat_unwatch` and `chat_list_watches` (merged from `p8-assistant-mcp`) call `WatchService`; `p8-assistant-tools-watch.mjs` pairs them, a report turn included. `emit` (`watch_decision`, `watch_reported`) is still a no-op until the Telegram relay listens.
8. **Manager news: cards and late replies; no mirror or failed cards.** `CardWakeSource` in `startup.rs` is the reference's card source (`createCardWakeSource`): pending `done`/`failed`/`urgent` and digest cards are news for the main session, kept pending in the `wake` column, given up after three failed turns (`MAX_ATTEMPTS = 3`, as in `manager-wake-sources.ts`); a new card schedules the main session. `manager_signals.rs` is the second source, late replies (`createLateReplySource`, also three tries) and the half of `manager-signals.ts` that feeds it: `send_to_session` and `create_session { manager }` note an Assistant message to a manager that nothing claimed (`expectReply`, skipping the running turn when the message was queued; "taken" is `collab_unread.was_taken`), and the manager's next turn end with text is news for the asking Assistant chat, marked `userHasAnswer` when the follow-up tracker says that turn answered the user's reply on a card (asked from the follow-ups' own listener, before it, as the reference orders them). `p8-assistant-tools-manager-news.mjs` pairs a late reply, a claimed answer and a report card end to end, comparing what the wake turn's model received. Not ported from `manager-signals.ts`: cards mirroring other chats' approvals and questions, and the `failed` card after a manager turn fails (the lifecycle's `TurnEnded` carries no `stop`).
9. **The digest is not paired end to end.** The fixture seeds no manager chat, so the catch-up run finds nothing to ask and both servers leave `assistant_digest_state` empty; the digest state and card count are compared, but only in that empty case.
10. **Clean stop covers SIGTERM and SIGINT only** (no Windows handling), and the version recorded in the run log is the constant `0.26.48` that `/api/info` reports.
