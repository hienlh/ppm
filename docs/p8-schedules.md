# P8 Schedules (prompt kind)

Pinned reference: `b22b8718a85105537545ea20077409a2586a75a9`. Code: `ppm-server/src/schedules/`.

## What is built

- `/api/schedules`: list (`?session=`, `?task=`, `?enabledOnly=`), create, read, edit, delete, `dismiss`, `run-now`, `runs`, `owner`. Every successful write sends `schedules:changed` on `/ws/global`.
- The timer: fires enabled tick schedules on their cron, records a run row first, runs the prompt through the Claude CLI in the project folder in the schedule's own chat ("Schedule: <name>"), then stores the output, cost and context figure and moves `next_fire_at`.
- Start-up hygiene: runs still `running` after 2 hours become `error` "orphaned: server restart", runs older than 30 days are deleted, enabled schedules get `next_fire_at` recomputed from now (no catch-up).
- Rotation: a run that leaves more than 80% of the model's context window used moves the schedule to a fresh chat for its next run (`rotated_to_session_id`).
- Cron: `croner` 3 plus a port of croner JS 9.1's day/zone arithmetic (`cron.rs`), checked against a 4,736-case oracle recorded from the reference (`tests/fixtures/cron-oracle.json`, regenerated with `tests/fixtures/cron-oracle.mjs`), DST edges for New York, London, Lord Howe and Auckland included.

## Gaps (unavailable on purpose, answer 501, not contract deviations)

- Script schedules and session schedules: create/edit with `kind` other than `prompt`.
- `GET/POST /api/schedules/owners` (owner backfill), `POST /api/schedules/import`, `GET /api/schedules/{id}/export`, `/logs`, `/state`.
- Codex schedules (`provider_id` other than `claude`): the run records an error.
- Cron syntax the reference reads differently from `croner` and is refused here: `?`, a weekday followed by `L` (`5L`), `W` in the day of month, `+`, and spaces around the pattern.
- The CLI's own context window (`cliContextWindow`): only the model's window from the result's `modelUsage` is used.
- Task reminders (`task` is always `null`) and the `schedule-delivery-chat` handling.
- Notification delivery: `notify.rs` logs "notification NOT delivered". It must be wired to the notification dispatcher (`notifications::broadcast(&Server, kind, Payload, Options)` on h2) at integration. The phase gate cannot pass before that.

## Deviations

None so far. Two behaviours that look like deviations are matched on purpose and compared in the paired record:

- A schedule id that is not all digits is no route: a GET answers the app shell, any other method the plain 404 (`numeric_ids` in `mod.rs`, over `app_shell` in `main.rs`).
- `owner_title` / `target_title` come from `session_titles` only (an explicit title), so a chat that was just created reads `null`. The table is created by `schedules/schema.sql` with the reference's definition; whatever later writes a chat's title (rename, inherited title) must write it there.

## Tests

- `cargo test -p ppm-server schedules` (`TZ=UTC`): the cron oracle and the run helpers.
- `tests/contracts/p8-schedules.mjs` through `tests/contracts/run-p1.sh p8-schedules` (or beside another checkout's run: `PPM_RS_BINARY=<exact binary> tests/contracts/run-on-private-ports.sh p8-schedules`, ports 8333/8335): both servers driven with the same requests (about 45 refusals, create/edit matrix, runs, a slow run, owners, deletion, events), then a real-minute tick and a restart of both servers.
