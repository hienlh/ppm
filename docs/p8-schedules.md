# P8 Schedules (prompt, script, and session kinds)

Pinned reference: `b22b8718a85105537545ea20077409a2586a75a9`. Code: `ppm-server/src/schedules/`.

## What is built

- `/api/schedules`: list (`?session=`, `?task=`, `?enabledOnly=`), create, read, edit, delete, `dismiss`, `run-now`, `runs`, `owner`, `owners` (backfill), `import`, `export`, `logs`, `state`. Every successful write sends `schedules:changed` on `/ws/global`.
- Prompt schedules: the timer fires enabled tick schedules on their cron, records a run row first, runs the prompt through the Claude CLI in the project folder in the schedule's own chat ("Schedule: <name>"), stores the output, cost and context figure, moves `next_fire_at`, and tells the user (`notify.rs` → `notifications::broadcast("schedule", …)`: "Schedule: <name> — done|error").
- Start-up hygiene: runs still `running` after 2 hours become `error` "orphaned: server restart", runs older than 30 days are deleted, enabled schedules get `next_fire_at` recomputed from now (no catch-up for prompt and script schedules), reminders of finished tasks are deleted.
- Rotation: a run that leaves more than 80% of the model's context window used moves the schedule to a fresh chat for its next run (`rotated_to_session_id`).
- Script schedules (`schedules/script/`): definition rules, inputs and encrypted secrets (`secrets.rs`, `<home>/account.key`), state, templates, logs, import/export; ticks (also on a seconds cron, paired on a live `*/5 * * * * *` clock tick) and always-on scripts under a supervisor (back-off 5 s doubling to 300 s, 10 min counts as stable, 60 s heartbeat, 5 s stop grace) run by the bun harness (`harness.js`, JSON lines on `NODE_CHANNEL_FD`); the single-instance guard; `ctx.save`, `ctx.notify`, `ctx.ai.ask`, `ctx.ai.chat` (one chat per key, named once, a new chat that wrote nothing is deleted again, `wait: false` turns handed out by `ctx.ai.finished()`; `script/chat.rs`) and the start-up `cleanupAiTurns`.
- Session schedules (`session.rs`, `dispatch.rs`, `run_block.rs`): a prompt delivered into one existing chat. Target rules (no assistant or design chat, no unsupported provider, a chat PPM knows, at most 20 per chat), create/patch/resume/retarget, one pending fire per schedule (coalescing, one catch-up at start), delivery once the chat is idle (waits on the chat's own events, counts a fire as run from the `turn_started` carrying its message), retry back-off 60 s / 300 s / 900 s then pause, Stop holds the delivery, a hollow chat (no conversation written) pauses the schedule, the run block (`encode`, `neutralize_ppm_tags`). Deleting a chat through `DELETE /api/project/:name/chat/sessions/:id` (or bulk delete) removes its session schedules (including migrated Codex aliases), broadcasts `schedules:changed`, and re-arms the scheduler (with `schedules_follow_chat_delete` retained as a SQLite safety net).
- Owner backfill (`backfill.rs`): `GET/POST /api/schedules/owners` read `<home>/session-trace.db`, match the creating tool's answer to a schedule by id, name and a 15-minute window, and prefer the one chat of the project the schedule's inputs name.
- Task reminders (`task_reminder.rs`): `POST /api/tasks/:id/reminders`, `task` / `task_id` on a session schedule (an open task of the chat's own project), the `task` link on every overview, and deletion of a task's reminders when it is closed or deleted (after every `tasks:changed` event, whatever wrote the task, and once at start).
- Task times (`task_milestones.rs`, ppm/270): a task's due time (`dueAt`) and milestones (`tasks/milestones.rs`, table `task_milestones`) each get one one-off session schedule bound to the task (`task_id`) and to its row (`schedules.milestone_id`), aimed at the task's working chat, else the project's manager chat. A reconciler runs at start and after every `tasks:changed` or `schedules:changed` event: it removes the schedule of a time that changed or went, forgets the schedules of a closed task (reopening schedules its times again), moves a pending one to the chat now working on the task, and makes the missing ones. A schedule the user deleted is not made again; the task then warns instead. `GET /api/tasks/:id` answers `wakeWarnings` (a time in the next 24 h with no enabled schedule bound to the task, or aimed at its working or manager chat, firing in the hour before it), and the manager's PPM Tasks news repeats them every turn they hold.
- Log lines (INFO): `[scheduler] … schedule N (name) delivered; its turn T started` when a session schedule's message opens its turn, `[chat] turn started turn=… message=…` for every turn, `[collab] send_to_session to … delivered|refused|held …` and `[assistant-cards] report_to_assistant kind=…: …` with the tool's answer.
- Cron: `croner` 3 plus a port of croner JS 9.1's day/zone arithmetic (`cron.rs`), checked against a 4,736-case oracle recorded from the reference (`tests/fixtures/cron-oracle.json`, regenerated with `tests/fixtures/cron-oracle.mjs`), DST edges for New York, London, Lord Howe and Auckland included. A `?` is the matching field of the moment the pattern is read, and a weekday followed by `L` (`5L`) is the weekday, as croner reads them; `W`, `+`, a bare `L` weekday and spaces around the pattern are refused by both servers (the message differs, and is scrubbed in the paired record).

## Gaps (unavailable on purpose, not contract deviations)

- Codex schedules (`provider_id` other than `claude`): the run records an error. There is no `codex` binary on this host, so a paired run cannot be recorded.
- The CLI's own context window (`cliContextWindow`): only the model's window from the result's `modelUsage` is used.
- Session-schedule contract coverage still missing: the Stop hold and the back-off ladder (no test of either kind yet). A fire missed while the server was off is covered: restart delivers it once (here into an empty chat, so it pauses).

## Deviations

- `ctx.ai.ask` reports `costUsd: 0` and does not forward `effort`.
- `ctx.ai.chat`: a busy chat's `waitingOn` has no `since` and no `account` is reported (Rust emits no `account_info`); a chat's title is written to `chat_sessions` and `session_titles`.
- Task reminders and the task link read the task store directly: a task is "closed" by its status group, and the project key is matched by folder.

Two behaviours that look like deviations are matched on purpose and compared in the paired record:

- A schedule id that is not all digits is no route: a GET answers the app shell, any other method the plain 404 (`numeric_ids` in `mod.rs`, over `app_shell` in `main.rs`).
- `owner_title` / `target_title` come from `session_titles` only (an explicit title), so a chat that was just created reads `null`. The table is created by `schedules/schema.sql` with the reference's definition; whatever later writes a chat's title (rename, inherited title) must write it there.

## Tests

- `cargo test -p ppm-server schedules` (`TZ=UTC`): the cron oracle, the run helpers, secrets, target refusals (Assistant + unsupported providers), the backfill and reminder parsers, and the task-time reconciler. `cargo test -p ppm-server milestones` checks the task times and their warnings; `tests/e2e/timed-tasks-e2e.mjs` runs them against a scratch server.
- `tests/contracts/p8-schedules.mjs` through `tests/contracts/run-p1.sh p8-schedules` (or beside another checkout's run: `PPM_RS_BINARY=<exact binary> tests/contracts/run-on-private-ports.sh p8-schedules`): both servers driven with the same requests (refusals incl. Assistant chat target, create/edit matrix, chat-delete `schedules:changed` parity, runs, a slow run, owners, deletion, events), a real-minute prompt tick, a real 6-field (`*/5 * * * * *`) seconds script tick + notification feed check, and a restart of both servers.
