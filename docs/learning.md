# Learning (ppm/154)

PPM measuring how chats go and, in later phases, learning from it. The plan and the phases are in
`plans/261215-ppm154-self-improving-agents-design.md`. ppm-rs only: TS does not have it (`ts-sync.md`, `deviations.md`).

| Phase | What | State |
|---|---|---|
| A | Run scorecard: a grade per finished turn, a line under a rough or failed turn, the Learning window | built (`feat/p154a-scorecard`) |
| B | Lesson cards after rough runs, approved before they reach any rules | planned |
| C | Lesson effects and retiring | planned |
| D | Project skills written by the AI, behind a card | planned |
| E | Probes | planned |

## Phase A: the run scorecard

### What the user sees

- **In a chat.** When the last turn was rough or failed, one quiet line sits under it, above the composer:
  `Rough run · you corrected it · 2 tool errors` or `Failed run · hit the turn limit`, with **Runs** on the right.
  A clean or stopped turn shows nothing. The line goes away when the next message is sent, and comes back after a
  reload (the server sends it in the chat's greeting). The PPM Assistant's chats do not show it.
- **The Learning window.** Opened from the rail (gauge icon, under Schedules), the phone drawer's Learning tile, the
  command palette ("Learning") or a chat's **Runs** (which picks that chat's project). A floating window on a desktop,
  a tab on a phone. It has:
  - a project picker (All projects or one) and 7 / 30 day chips;
  - a totals line: `12 runs · Clean 82% · Rough 9% · Failed 9% · Corrections 2 · Avg cost per closed task $0.41`
    (shares leave out stopped turns; the cost appears once a closed PPM task has a linked chat with a known cost);
  - the rough and failed turns, newest first, each with its chat's title, why, the project and when; a click opens the chat;
  - **Grade each run**, the scorecard's switch (on by default). Off: nothing new is recorded, rows already kept stay.

### How a turn is graded

No model is called: the grade comes from what the session trace (`session_trace.rs`) already sees.

| Grade | When |
|---|---|
| `cancelled` | the person stopped it (`cancelledBy`, `interrupted`, `turn_aborted`), or the tab's consumer closed mid-turn |
| `failed` | the provider died mid-turn (`run_failed`), the turn never ended (`no_done`), or its result subtype starts with `error` (`error_max_turns`, `error_during_execution`) |
| `rough` | corrected by the next message, an approval denied, any `error` event, 3 or more tool errors, or a spec check whose tests did not load, found none or timed out |
| `clean` | anything else |

A **correction** is the person's next message (typed in PPM or sent from Telegram) within 30 minutes that reads as one:
it starts with words like "no,", "wrong", "sai", "không phải", "làm lại", "I told you", or contains "that's wrong",
"sai rồi", "hiểu sai"… Openings that only look like one ("no problem", "không sao", "stop the server") do not count.
Word lists only (`is_correction` in `learn/scorecard.rs`), so it errs on the side of missing one.

A Codex turn that fails sends an `error` and then a `success` `done` (as TS's mapper does), so it grades **rough** ("1 error").

### Data

`run_outcomes` in `ppm-rs.db` (schema 6, `learn::ensure_schema`): one row per graded turn with the session, project,
provider, turn id, origin, start and end, grade, how it ended, the counts above, the cost and tokens when the provider
reported them (Codex's 0 is stored as unknown), and the spec task and verdict when a spec check ran for the chat.
Rows older than 180 days are deleted as new ones are written. The switch is the `learn` settings row (`{"scorecard": bool}`).

### API

- `GET /api/learn/runs?project=<name>&days=<1-180>` (default 7 days, every project): `{since, days, enabled, totals, costPerClosedTask, runs, projects}`.
- `GET /api/learn/sessions/{id}/runs`: one chat's rows, newest first (at most 100).
- `GET /api/settings/learn`, `PUT /api/settings/learn` with `{scorecard: bool}`; any other key is a 400.
- Chat socket: `run_outcome` `{sessionId, outcome}` after each graded turn; `session_state.runOutcome` (the last row when
  it was not clean, else null; null while a turn runs).

### Code

- Server: `ppm-server/src/learn/` (`scorecard.rs`: tally, grade, corrections, store, summary; `mod.rs`: schema, the
  chat's sink, routes), `session_trace.rs` (the tally per turn), `chat/socket.rs` (sink, greeting, hard limits),
  `specs/testing.rs` (the spec verdict).
- Web: `src/shared/run-outcome.ts` (types and words), `use-chat.ts` (`runOutcome`), `components/chat/run-outcome-line.tsx`,
  `components/learning/`.
- Tests: `cargo test learn:: session_trace::` (12G lock), `bun test tests/web/run-outcome*`, e2e
  `tests/e2e/learn-scorecard-e2e.mjs` (fake Codex app-server `tests/e2e/fixtures/learn-fake-codex.py`: `FAIL` fails a
  turn, `CRASH` kills the app-server mid-turn; no account is spent).
