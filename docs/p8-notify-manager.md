# P8 `POST /api/tasks/notify-manager`

"Tell the manager now": one turn to a project's manager chat carrying what changed in its tasks since the manager was last told. Reference: TypeScript pin `b22b8718` (`routes/ppm-tasks-actions.ts`, `ppm-tasks-deliver.ts` `wakeManager`, `ppm-tasks-wake-budget.ts`, `assistant-send-guards.ts`, `ppm-task-manager-news.ts`).

## Behaviour

Body `{ project }` (a registered PPM project's exact name). Answers are `200 { ok, data }` except the first two:

| Case | Answer |
|---|---|
| no usable name (missing, empty, not a string, body not a JSON object) | `404 project_not_found`, "Name a project" |
| name of no registered project | `404 project_not_found`, "No PPM project named X" |
| tasks switched off for the project | `404 tasks_off`, "Tasks are switched off for X" |
| no manager chat | `{ sent:false, reason:"no_manager" }` |
| nothing new to say | `{ sent:false, reason:"nothing_pending" }` |
| the wake budget refuses | `{ sent:false, reason:"budget", error }` |
| a wake of the project is already on its way, or the chat could not take the turn | `{ sent:false, reason:"error", error }` |
| delivered | `{ sent:true, sessionId }` (the manager chat) |

- **News** is what `task_history` rows past the project's `manager_news_history_id` and the `task_link_state` rows changed after `manager_news_at` say, minus changes made by a manager (they are not news to it). One line each, in the reference's wording: `- wake-project/7 "Title": status → Done by You on Telegram (while the user was away) — reason`, `- pr owner/repo#1: {"state":"open"}`. Titles are cut at 120 characters, reasons at 200, link errors at 80 and link states at 160 (UTF-16 units, an ellipsis after the cut); every line has its line breaks folded and its PPM-looking tags defused. More than 60 lines: the first 60 and `- …and N more`.
- **Delivery** is `send_project_turn` (the same door a decision's option uses), as origin `ppm_ui`: it never answers a card and, behind a running turn, waits for it. Text: `PPM Tasks — You asked PPM to tell you now about changes in <project>:` then the lines.
- **Cursor**: moves (never backwards) only once the chat took the turn. A wake that found nothing, was refused or failed leaves the news for the manager's next turn.
- **Concurrency**: one wake per project at a time (an in-process set); a second one answers the `error` above at once.

## Send budget

`wake_budget.rs`. The same limits as the Assistant's unattended messages to managers, counted under one sender per project, `ppm-tasks:<project key>`: **6 an hour, 20 a day**, and the per-manager limit (`ai.session_collab.maxAutoMessagesPerPair`, rounded and held to 1..200, default 20). A limit reached pauses the sender; a refusal reads `Refused: PPM Assistant has used its 6 messages an hour on its own and is paused until the user replies. Tell the user what you wanted to ask.` Quiet hours do not hold these.

- This route is always the user asking, so each request first lifts the project's pause and restarts its pair count (as the user typing in the manager chat would). What still refuses a user is the hour's or day's count, which a pause does not reset: the seventh wake in an hour is refused, and asking again is refused again.
- A wake whose send failed gives its place back (`release`): the count and the pair count go down again.
- State: settings row `ppm_tasks_wake_budget_state`, `{version:1,sends:{sender:[ms]},paused:[…],pairs:{"sender manager":n}}`, the reference's shape (its `config` row). Every reservation is one `BEGIN IMMEDIATE` transaction over that row, so requests arriving together cannot all pass and a second process sees the same counts. The reference keeps the state in memory and persists after each change.

## Deviations and gaps

- The handed-off work checker (`tasks/child_check/`, TS `child-check/` at 69d9b19fd^) wakes through the same door, `wake::wake`: `ppm: true` (header `PPM Tasks — handed-off work in …:`), `unattended: true` (a `watch` turn that answers `busy` when the manager chat is mid-turn or showing a card; charged like any wake, its place given back when it does not go), its findings first as `extra_lines` so the 60-line cap cuts the news rather than them. An OK on the card it posts when no wake could go (`card_forward::wake_for_checker_card`, TS `checker-card-ok.ts`) wakes with the user as actor, `over_budget_once` (sent once, uncounted, past a refusing budget) and a `card-` client id. `wake_budget::reserve` takes `by_user`, and `wake_budget::user_wrote_to_manager` (`on_user_wrote`) is wired synchronously on user WS/Telegram messages (`chat/socket.rs::publish_user_message`) and forwarded Assistant card replies (`assistant/chat_control.rs::user_wrote`), verified by unit tests in `wake_budget.rs` and paired `p8-gate-e2e`.
- The checker also tells of chats, not only tasks (`child_check/chat_alerts.rs`, TS `child-chat-alerts.ts` at db55614c5), through the same wake and the same card: a failed turn of a chat its manager handed work to (at most twice per episode; a stop by the user or a rate limit is not one), a memory wait past 30 minutes (again past an hour in all; also a line of news for the PPM Assistant, `memory-waits` wake source, never urgent), and a wake no turn answered within 5 minutes (`wake_debts.rs`, fed by `Lifecycle::Woken` from the memory guard and from a background task's end). A chat finding is keyed `chat:<state>:<session>` for the busy-manager retries; only task findings move `task_child_checks` counts. A task whose chat waits on `memory_wait`, or was woken from one moments ago, stays `running` (`waiting_memory` is never stored), and its "went idle" is dropped when the chat alerts already spoke of that stop.
- The checker writes `task_child_checks` column for column as the reference does, so a database imported from PPM 0.27 carries on its counts; its times may be REAL there (a subagent file's mtime has a fraction), so every reader casts them to whole milliseconds.
- A chat that cannot take the turn answers `reason:"error"` in both servers, but the error text is each server's own.
- `short` never splits a character, where JavaScript's `slice` can cut a surrogate pair in half.
- The reference's news formatter is registered when `ppm-task-manager-news.ts` loads; its wording is used unconditionally here (the contract shows the reference's server loads it).
- A project whose recorded folder is no registered project any more: the reference's chat door answers "Project … is not registered any more"; Rust's answers its own refusal. Both are `reason:"error"`.

## Verifying

`scripts/locked-cargo.sh test tasks::` for the unit tests (`wake_budget.rs`: hourly pause, lift, release, pair limit, clamp; `wake.rs`: wording, cursor, manager's own changes, concurrency set). The paired contract `p8-notify-manager` (ports 8343/8345, own `CARGO_TARGET_DIR`) drives both servers through the same script against the synthetic Anthropic API and compares 17 recorded steps: naming the project, tasks off, no manager, nothing pending, the first wake's exact text, "told once", a manager's own changes, kinds/origin/away/reason/truncation/tags, link states, the 60-line cap, a chat that cannot take the turn (cursor, budget and chat untouched), four wakes at once, the sixth wake, the seventh refused with the budget state, asking again, and tasks switched off later.

```
CARGO_TARGET_DIR=<own dir> scripts/locked-cargo.sh build <dir>
PORT_RUST=8343 PORT_REFERENCE=8345 PPM_RS_BINARY=<dir>/ppm-server tests/contracts/run-on-private-ports.sh p8-notify-manager
```

The runner needs `dist/web/index.html` in the checkout (`run-p1.sh` checks it); the fixture's probe on port 8295 gained a `wakes` list (the text of each wake the synthetic API received).
