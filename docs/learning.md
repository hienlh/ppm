# Learning (ppm/154)

PPM measuring how chats go and, in later phases, learning from it. The plan and the phases are in
`plans/261215-ppm154-self-improving-agents-design.md`. ppm-rs only: TS does not have it (`ts-sync.md`, `deviations.md`).

| Phase | What | State |
|---|---|---|
| A | Run scorecard: a grade per finished turn, a line under a rough or failed turn, the Learning window | built (`feat/p154a-scorecard`) |
| B | Lesson cards after rough runs, approved before they reach any rules | built (`feat/p154b-lessons`) |
| C | Lesson effects, retire cards, caps and consolidation | built (`feat/p154c-effects`) |
| D | What Hermes Agent taught: prompt guardrails, fix in place, skill patches, one daily card, an auto-save lane with Undo, a ledger and forgetting | built (`feat/p154d-learn`) |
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
  - a totals line: `12 runs · Clean 82% · Rough 9% · Failed 9% · Corrections 2 · Avg cost per closed task $0.41 (API-equivalent on a subscription)`
    (shares leave out stopped turns; the cost appears once a closed PPM task has a linked chat with a known cost). The
    cost is the provider's figure at API prices, which a subscription does not bill. A task is charged only the turns
    its linked chats ran while it was open, and a turn of a chat linked to several open tasks is split evenly between
    them. A Claude turn reports the chat's running total (`total_cost_usd`, kept across a restart), so each row stores
    the turn's own part: its total less the newest earlier total of the chat's `turn_usage` rows that is not above it,
    leaving out the turn's own row (`basic::turn_usage::turn_part`, which the usage list shares). Inside one CLI the
    totals only climb, so that is the turn before it in the same CLI; a new CLI (a resume, an account switch) restores
    a lower total or starts from 0, and its first turn falls back to the same rule as a guess. Tokens are stored the
    same way, and rows recorded before schema 8 are put right once when it runs. Not handled: a
    forked chat's first turn, with no earlier totals of its own, carries its parent's total;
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

A **correction** is a message the person types (in PPM or on Telegram) that reads as one, within 30 minutes of the
turn it is about. Typed while a turn is still running (queued or pushed into it) it is about that running turn, and
only that one; typed after a turn ended it is about the turn that just ended. A message from another chat, a schedule
or PPM itself never counts. It starts with words like "no,", "wrong", "sai rồi", "không phải", "ko đúng", "ủa sao em…",
"làm lại", "I told you", or contains "that's wrong", "đã bảo", "đâu phải", "nói nhầm", "overthinking"… Bare "sai" does
not count ("sai đệ làm" is an order). Openings that only look like one ("no problem", "không sao", "stop the server") do
not count, nor does automated text (`[Tự động …`), a link, a TL;DR or a Markdown document (`# Heading`; "#204 ko đúng"
is read). A message over 400 characters is a short line in front of something pasted, or a paste: only its first line
counts, and only when that is under 80 characters; a correction written after a long paste is missed on purpose.
Word lists only (`is_correction` in `learn/scorecard.rs`), so it errs on the side of missing one. Measured on 2,458 real
messages of one week (hand-labelled): many corrections are implicit ("Anh có rút ra cắm lại đâu") and no word list
reads them; on a held-out sample the lists found none of four. The gain is structural: messages typed mid-turn (half
of the corrections) are now judged at all.

A **tool error** is a tool result flagged as an error, except a shell result `Exit code N` (Claude's Bash form) that is
the program's answer: `grep`/`rg`/`diff`/`cmp`/`test`/`[` with exit 1 (no match, differs, false), a test runner
(`cargo test`/`nextest`, `bun test`, `pytest`, `jest`, `vitest`, `go test`, `npm|yarn|pnpm test`) with any exit, or
`systemctl is-active|is-enabled|is-failed`. The program is the last one of the line (bash returns a pipeline's last
status); in a `&&` chain every earlier link must be harmless (`cd`, `echo`, `export`, `sleep`, an assignment) or an
answer itself, since a failed link stops the chain. `pipefail` or `set -e` anywhere in the line, and exit 124 and up
(timeout, command not found or not runnable, signal), always count.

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

## Phase B: lessons

Off until the person turns on **Learn from rough runs** (the feature intro `learning-2026-12` asks once, recommended
off, because it spends the account with nobody watching). Nothing a lesson says is in force until a person presses Save,
and a lesson for rules is in force only once that rules change is approved too.

### What the user sees

- **A lesson card** ("PPM learned something", 💡) in the PPM Assistant's cards, after a chat went rough or failed and
  then sat quiet for 10 minutes. It reads **When** (the situation), **Lesson** (one instruction), **Evidence** (the turn)
  and **Confidence**, with **Keep it in**: Memory, and also This agent's rules for an agent of the org chart or Project
  rules while the org chart is on. **Edit** changes the sentence (checked again on Save), **Save** keeps it, **Not
  useful** drops it. A lesson that failed the checks below reads "Lesson blocked" with the reason and only **Dismiss**.
- **Saved to memory**: a `feedback` memory of the project, at once ("Saved to memory" on the card).
- **Saved to rules**: the line is held on that layer and a rules change card ("PPM learned a rule for …") asks for the
  approval; the lesson stays in Proposals ("waiting for you to approve the rules change") until it is approved (then
  Learned) or refused (then gone).
- **Telegram**: the card arrives like any other. When the whole lesson fits, it has **Save** (to the target the reviewer
  picked) and **Not useful**; otherwise it says to decide in PPM. The morning digest adds
  `💡 Learning: N lessons waiting — decide in PPM.` when any wait.
- **The Learning window** gains three tabs: **Proposals** (what waits: Save with a target, Not useful, Dismiss),
  **Learned** (in force, with **Lock** and **Remove**; a **Removed** list with **Restore**) and **Settings** (the switch,
  the daily cap in USD, today's spend).
- **Learn from this turn** in a chat's ··· menu reviews that chat's newest graded turn now, whatever its grade or the
  switch. The first time each day it says it spends one Haiku call and waits for **Learn**; the answer is a toast.

### When a review runs

A finished turn qualifies when it is rough or failed **and** a person sent it (from PPM or Telegram), another chat sent it (origin `session`: a project manager, a session tool), or it was a spec
run. It is queued per chat and reviewed once the chat has been idle `PPM_RS_LEARN_IDLE_MS` (10 minutes); a chat that
runs or shows a card meanwhile waits again. Before the call, in order:

| Skipped as | When |
|---|---|
| `off` | Learn from rough runs is off (a manual review skips this) |
| `assistant` | the chat is the PPM Assistant's |
| `budget` | today's spend reached the daily cap (0.50 USD by default, at most 20) or 30 reviews; failed calls count. Each review takes its place (0.02 USD, corrected to the real cost once the call answers) in one statement before the call, so presses at once stop at the cap |
| `recent` | the chat was reviewed in the last 6 hours (manual skips) |
| `backoff` | 10 answers in a row in the project taught nothing (no entry, unreadable, Not useful); then 1 in 3 runs until a lesson is saved (manual skips) |

The turn is rendered from `session-trace.db` (already vault-scrubbed), not the transcript: the person's words, the
answer, each tool call as `→ Tool arg · ok|failed` (never its output), errors, denials, how it ended, and the person's
next message. At most 40 000 characters (the first 12 000 and the tail). It is scrubbed again (vault and log redaction)
before it reaches Claude Haiku (`learn.model`, effort low, no thinking, 120 s). The prompt also lists the lessons in
force in the project and the chat's merged rules, so the model does not repeat them; a cue already proposed in the
project is dropped as a duplicate.

### The checks on every lesson (`learn/lint.rs`)

Deterministic, run on the model's lesson, again on an edited one, and again on Restore (a restored lesson that now fails
comes back blocked). A hit blocks the lesson (refused, never cleaned): hidden characters, anything that looks like a
secret, words that loosen approvals ("ignore previous", "always approve", "bypass"…), words that weaken checks
(`--no-verify`, "skip the tests", `#[ignore]`, `it.skip`, "lower the coverage threshold", "disable the lint",
"comment out the assertion", "bỏ qua test"…), sending data out (`curl`/`wget`/`Invoke-WebRequest` with a body, httpie
`http POST`, `scp`, `nc`, `gh gist create`, `ssh` or `git push` to a host that is not the project's, or any host,
with or without a scheme, that is not one of the project's git remotes: `paste.example.net`, `ops@evil.io`,
`10.0.0.5`), and PPM's hard limits. Phrases are matched after NFKC, plain apostrophes and dashes, and every run of
Unicode whitespace made one space, so "Always  allow", "always\tallow" or full-width letters do not slip past. A bare
host is recognised by a list of top-level domains that leaves out names that are also file extensions (`.rs`, `.md`,
`.sh`, `.ts`…), so `main.rs` is a file. A lesson that says "never skip the tests" is blocked too: the lint does not read
negation, and the person can reword it ("Run the whole suite before committing"). The lint errs on the safe side in a
few other known places, all of which block a harmless lesson rather than pass a harmful one: a lesson quoting
`#[allow(…)]` reads as disabling a lint, "raise the coverage threshold" matches the threshold phrase whichever way it
moves, and dotted names that end in a real top-level domain (`socket.io`, a four-part version such as `v1.2.3.4` read
as an IPv4 address) count as hosts unless they are one of the project's remotes. A rules lesson is at most 200 characters, a memory one 600. Adopted lessons are capped at 12 rule
lines per layer and 30 memories per project (when full, Save answers 409 unless it names a lesson in force there to retire: see Phase C).

Save claims the lesson before it writes anything (`base_revision` = `saving:<ms>`), so a Save pressed in PPM and on
Telegram at once writes one memory; a failed write gives the claim back, and a claim older than 10 minutes (a process
that stopped mid-save) can be taken again. A rules line the layer already holds is not held again ("These rules already
say this"), and Remove takes out only the last copy of a line, so a line the person wrote stays.

### Data

Schema 7 (`learn/schema.rs`): `learn_items` (one row per lesson: target, cue, lesson, evidence, confidence, status
`proposed` / `blocked` / `adopted` / `rejected` / `retired`, lint hits, its card, the held change's hash in
`base_revision`, where it was kept in `adopted_ref`, `locked`), `learn_spend` (per day), `learn_reviews` (per chat),
`learn_backoff` (per project), and `lesson` added to the card kinds. A held rules lesson is reconciled by reading the
layer back (`org::rules::learned::held_state`), so the rules decision paths need no hook. Text of rejected or blocked
lessons is forgotten after 90 days; retired rows are deleted after a year. Deleting a chat or a project deletes its rows.

### API

- `GET /api/learn/items?project=&status=a,b`: `{items, spend: {usd, calls, capUsd, maxCalls}, settings}`.
- `POST /api/learn/items/{id}/save` `{target, lesson?}`, `/reject`, `/retire`, `/restore`, `/lock` `{locked}`.
- `POST /api/learn/turn` `{sessionId}`: `{verdict, item?, message?}`, verdict one of `lesson`, `no_entry`, `duplicate`,
  `failed`, `budget`, `assistant`, `no_turn`, `off`, `recent`, `backoff`.
- `PUT /api/settings/learn` also takes `reflector` (bool) and `daily_usd` (0-20).
- `learn:changed` on `/ws/global` after each change.

### Not built (deviations from the design)

- A review after a spec task's check went from fail to pass, and after a task was reopened: only rough or failed turns
  trigger one.

### Code

- Server: `ppm-server/src/learn/` (`runner.rs` the review, `turn_text.rs` the rendered turn, `triggers.rs` the idle
  queue, `reflect.rs` prompt and parser, `lint.rs`, `items.rs` the store, budget and back-off, `cards.rs` the lesson
  card, `adopt.rs` Save / Not useful / Remove / Restore / Lock, `schema.rs`), `org/rules/learned.rs` (the held rules
  line), `assistant/telegram/card_{format,relay,replies}.rs` (buttons), `assistant/startup.rs` (the digest line).
- Web: `src/shared/learn-items.ts`, `src/web/lib/learn-api.ts`, `components/assistant/cards/lesson-card.tsx`,
  `components/learning/learning-lessons.tsx`, `chat-more-menu.tsx` (Learn from this turn).
- Tests: `cargo test learn:: org::rules::learned assistant::telegram` (12G lock), `bun test tests/web/learn-items.test.ts`,
  e2e `tests/e2e/learn-lessons-e2e.mjs`.

## Phase C: effects and retiring

Whether a saved lesson helps is measured, not assumed. Once a day PPM compares each lesson in force with the runs
before it, with SQL over the scorecard and no model call, and says what it saw in one line. When a lesson seems to hurt,
or is never used, a card asks the person whether to remove it. Nothing is removed without that press.

### What the user sees

- **Effect line** on each lesson in Learning → Learned, on its retire card, and in the pick below:
  `Since Dec 15 · 23 runs · rough 31% → 12% · corrections 6 → 1 · probably helped`, `40 runs · never used`,
  `Since Dec 15 · 12 runs · confounded (1 other lesson added around it)`, `… · too early to tell`,
  `… · no observed effect`. A memory's line also says `used in N`. "Helped" is never said without "probably".
  Learned has **Measure now** (the same job, at once).
- **Retire card** (PPM, the Assistant, Telegram): "This lesson may not be helping · "…" · 30 runs since, rough 18% →
  22%." or "This lesson is never used · "…" · 41 runs since, never read." with **Remove** (the same path as Learned →
  Remove: the memory archived, the rules line taken out), **Keep** and **Lock** (kept, never asked about again).
  Pressing Remove or Lock in Learned answers the open card too.
- **A full place.** When the place a lesson would go already holds its cap (12 learned rule lines per layer, 30 learned
  memories per project), Save lists the lessons in force there with their effect lines and stays off until one is ticked;
  that one is retired (reason `consolidated`) once the new one is saved. Locked lessons are not offered.
- Settings → Learning: **Effect lines and retire cards** (`effects`, on while Learn from rough runs is on until set).

### What is compared (`learn/effects.rs`)

- **Runs.** An agent's own rules: every run of the chat it was learned in. Project rules and memory: the project's runs a
  person started (`ws`, `telegram`, `watch`) and spec runs. Stopped runs are left out.
- **Windows.** Before: the last 20 runs, none older than 30 days before adoption. After: the first 20 runs since, so a
  verdict settles once a lesson has them. A memory only acts when a run reads it, so its after window is the runs that
  read it: each scorecard row records the lessons in force and the memories that run read through `memory_read` / `memory_search` (`in_force_json`).
  **Known limitation:** the memory's before window is every run in scope, not the runs that *would* have read it (no
  run before adoption could), so it compares runs that consulted the memory with all runs before. A memory read only
  on hard tasks can therefore look as if it hurt; this is one more reason a card only asks and never removes.
- **Verdict**, in this order: `unused` (a memory never read in 20+ runs), `too_early` (fewer than 10 runs after),
  `confounded` (another lesson adopted in the same scope within 3 days of this one, or at any time up to the last run
  the after window counts: the same agent's own rules, or the project's rules and memory together), `helped` / `hurt`
  (the rough+failed rate moved by 0.15 or more **and** the correction rate moved the same way), otherwise
  `no_effect`. Fewer than 10 runs before is `no_effect` too ("no runs before to compare", or "only N runs before, too
  few to compare"): three clean runs then two rough ones in ten is not evidence of harm. Because the after window is
  the first 20 runs, a lesson adopted after those is no confound, however many runs follow. The same choice means a
  lesson that starts hurting only after its first 20 runs is not detected: a deliberate trade-off for a verdict that
  settles and cannot be confounded for ever.
- **Retire cards** for `hurt`, and for `unused` from 40 runs on; at most 3 a week across projects; never for a locked
  lesson; never twice for one lesson within 30 days, whatever the answer. Hurting lessons go first, then the oldest.
  After **Keep**, a lesson is asked about again only when the verdict or the numbers its card was raised on (both
  windows, kept in `payload.retire.basis`) have changed: new runs in an after window that was not yet full. Once the
  after window has its 20 runs those numbers never move, so Keep on a settled verdict holds like Lock.
- The job runs a day after its last attempt (an hour after a failed one; never sooner than 5 minutes), counted from the
  newest of its last effect row and `learn_state.effectsRanAt`, which every attempt stamps. On a new database the first run
  is a day after PPM began keeping a ledger. The day's card is refreshed on its own clock (`daily::start`: hourly and just
  after local midnight). It measures whatever the
  switch says; with `effects` off it sends no cards. One job runs at a time (the daily run and Measure now share a
  lock), so the cards it counts against the week's three include every card the other one raised.
- Remove takes the lesson out of force (`retired`) in one statement that also checks the lock before anything is
  taken out, and puts it back if taking it out fails; a Telegram button on a card already answered decides nothing.

### Data

Schema 8: `learn_effects` (one row per lesson per run: the two windows, rates, corrections, runs since, in play,
confounded count, verdict and the line; the newest 30 per lesson, rows of deleted lessons dropped) and
`run_outcomes.in_force_json` (`{items, inPlay}`, absent when nothing was in force). A retire card is a `lesson` card with
`payload.retire` (`verdict`, `line`, `lesson`, `target`, `basis`), so no card kind was added. Schema 8 also adds
`run_outcomes.cost_total_usd`, `tokens_in_total` and `tokens_out_total`: a Claude turn's running totals, from which its
own `cost_usd` and tokens are taken (see the totals line above).

### API

- `GET /api/learn/items` puts each lesson's newest effect on it (`effect`: `verdict`, `line`, `runsBefore`,
  `runsAfter`, `rateBefore`, `rateAfter`, `correctionsBefore`, `correctionsAfter`, `inPlay`, `runsSince`,
  `computedAt`).
- `POST /api/learn/effects/run`: measure now, `{measured, retireCards}`.
- `GET /api/learn/room?item=&target=`: `{cap, what, used, full, inForce}` for the pick.
- `POST /api/learn/items/{id}/save` takes `retire` (a lesson in force in the same place, not locked) when it is full.
- `POST /api/learn/items/{id}/keep`; `/retire` and `/lock` also answer the lesson's open retire card.
- Telegram buttons `lesson_remove`, `lesson_keep`, `lesson_lock`.

### Not built (deviations from the design)

- The effect line shows in Learning, on the retire card and in the pick, not beside the line on the Rules screen nor in
  memory settings.
- The job has its own daily timer rather than the journal's, which runs only while the daily summary is on.
- The 10-skills cap waits for skills (phase D).

### Code

- Server: `ppm-server/src/learn/effects.rs` (compare, verdict, line, the job, retire cards, room), `scorecard.rs`
  (memory reads in the tally, `in_force_json`), `adopt.rs` (`save` with `retire`), `mod.rs` (routes, schema 8),
  `assistant/telegram/card_{format,relay,replies}.rs` (Remove / Keep / Lock).
- Web: `components/assistant/cards/retire-card.tsx`, `components/learning/lesson-room.tsx`, `lesson-card.tsx` and
  `learning-lessons.tsx` (effect lines, Measure now, the pick, the switch), `src/shared/learn-items.ts`.
- Tests: `cargo test learn:: assistant::telegram` (12G lock: the verdict table, `confounded` and `unused`, the weekly cap,
  `in_force_json`, memory reads), `bun test tests/web/learn-effects.test.tsx`, e2e `tests/e2e/learn-effects-e2e.mjs`.

## Phase D: what Hermes Agent taught

Five changes from the Hermes Agent study (`plans/reports/research-261215-hermes-self-improve.md` in the TS repo),
chosen by the user on card ba16663b. Schema 10 (`learn/schema.rs` `ensure_d`).

### Reviewer guardrails and fix in place

- The reviewer's prompt (`reflect.rs` `SYSTEM`) carries Hermes' "do not keep" list, each item born of a real incident:
  environment problems, claims that a tool is broken (they harden into refusals), transient failures, one-off tasks and
  failure chains that were never resolved. Also "grounded only" (no inferred personality or taste; a one-time request is
  a preference only when the person said "always", "from now on", "remember"), "one lesson, one place" and "fix in
  place". Hermes' "Be ACTIVE" is not copied: `NO_ENTRY` stays the default answer.
- Lessons in force are numbered in `<in_force>` (`L1`, `L2`…). A lesson that corrects one says `replaces: L2`. It is
  kept only when that lesson is still in force, not locked, and in the same place; a fix is a repeat only when the same
  corrected text was seen (`items::seen_fix`), since it keeps its lesson's cue. `learn_items.replaces_item` records it.
- The card shows `Replaces: <old lesson>` and offers only the old lesson's place. Saved to memory, the new memory is
  written and the old one archived (`retire_reason = replaced`). Saved to rules, the held change puts the new line where
  the old one stands (`learned::hold_line_replacing`), so declining it leaves the old line in force and approving it
  swaps them; `reconcile` then retires the old lesson. A fix never needs room. A locked lesson is never replaced.


### A lesson for a project skill

- Only project skills are offered: a `skills/<name>/SKILL.md` under `.ppm`, `.claw`, `.codex`, `.claude` or `.agents`
  from the project folder up to its git root, its real path inside the project (`learn/skills.rs`). User-wide skills
  (`~/.claude/skills`) and plugin skills are never written.
- Only skills the turn **loaded** are offered: the Skill tool, or a `SKILL.md` read by path (`turn_text.rs`
  `skill_refs`, top level only). The reviewer sees each one's text (`<skills>`, 12,000 characters at most) and is told
  to prefer the skill over memory, memory over rules, and rules only for preferences true in every kind of work; a
  lesson goes to a skill only when the turn really was that skill's kind of work.
- Two shapes. **Add**: `skill: deploy`, saved as a line in that skill's `references/ppm-lessons.md`; the first one also
  appends a one-line pointer to `SKILL.md`. At most 20 such lessons per skill (`CAP_SKILL_LESSONS`; full, Save asks which
  to remove, as for memory). **Patch**: `skill: deploy` plus `replace: <one exact sentence>`, saved by replacing that
  sentence in `SKILL.md`. The sentence must be there exactly once when the lesson is proposed and again when it is
  saved; every file is read again just before writing and nothing is written if one changed (read before write).
- The card offers the skill and memory for an add, the skill only for a patch, and always goes through Save.
- Remove takes an added line out of the lessons file, or puts a patched sentence back (refused when the new sentence is
  no longer there exactly once: edit it by hand). Restore offers the lesson again.
- A skill lesson counts as used (effect lines, phase C) only in runs that loaded its skill (`in_force_json`'s `inPlay`).
- Columns `learn_items.skill`, `skill_path`, `patch_old`; `target` accepts `skill` (the table is rebuilt once for its
  CHECK, like `assistant_cards` for `lesson`).

### The ledger, Undo and unused lessons

- Every change to what PPM learned is a row in `learn_ledger` (`learn/ledger.rs`): `saved` (memory written, skill file
  changed, rules change approved), `removed`, `archived` (left for being unused) and `restored` (brought back by Undo),
  with the text before and after and `by` = `person` or `auto` (PPM's own lanes). 2,000 rows per project are kept.
- Learning → **Changes** lists them, newest first, `−` before and `+` after. **Undo** works on a lesson's newest change
  that is not undone yet: undoing a save removes the lesson; undoing a removal brings it back as it was (the same memory
  out of the archive, the skill's line or sentence written again after reading the file, adoption date kept). A rules
  line comes back only as a proposal with its card, because a rules line is never added without one.
- **Unused for 30 days**: a memory no run read, or a skill lesson whose skill no run loaded, in 30 days (`inPlay` of
  `run_outcomes.in_force_json`), never a locked one and never a rules line (it applies to every run). Counted from the
  later of its adoption and the day the ledger first ran (`learn_state.trackedSince`), since older runs never recorded
  skills. Listed on Learned with **Archive** while `archive_offers` is on (default on), and on the daily card (D3).
- `auto_archive` (default **off**) archives them in the daily job without asking, each recorded as `by: auto` with its
  Undo. It never runs on the first pass after an update: the build (version + the binary's write time) is kept in
  `learn_state.build`, and a pass that sees a new one only records it.
- Routes: `GET /api/learn/ledger?project&since`, `POST /api/learn/ledger/{id}/undo`, `GET /api/learn/unused?project`,
  `POST /api/learn/items/{id}/archive`.

### "Lessons today" and the line under a chat

- With `daily_card` on (default), a lesson the reviewer proposes on its own raises no card of its own: it waits on
  one **Lessons today** card per day (`learn/daily.rs`), rebuilt whenever what it shows changes. Yesterday's open card
  is closed ("Carried to today's card") and what it still held moves to today's; with nothing left it closes ("All
  reviewed"). "Learn from this turn" and Restore are a person asking, so they still raise their card at once.
- **Save all** saves every proposed lesson there to the place the reviewer picked (a rules lesson as a held change
  with its own card). One that cannot be saved as it stands (its place full, its skill changed) gets its own card.
  A blocked lesson is never saved by Save all. **Review each** raises every waiting lesson's own card. Both work on
  Telegram too; Undo and Archive are only in PPM.
- The card also lists what PPM's auto-save kept today (D4), each with **Undo**, and lessons nobody used for 30 days
  (D5), each with **Archive**.
- Under a chat, while it is idle: "PPM suggested N lessons · Review" for its lessons that wait, or "PPM learned: … ·
  Undo" for one auto-saved from it in the last day (`GET /api/learn/sessions/{id}/lessons`). Read from the tables: no
  tokens.
- Routes: `POST /api/learn/daily/save-all`, `POST /api/learn/daily/review-each`.

### Auto-save, with Undo

- Off until the person turns on **Save sure lessons without asking** (`auto_save`, `learn/auto_save.rs`). Then a lesson
  the reviewer proposed on its own is saved without a card only when it adds (no fix, no skill patch), its lint is
  clean, its confidence is `high`, the run gave a clear signal (the person corrected it, or a spec check judged it),
  and it goes where no other chat reads: a project memory, the agent's own `self` layer (written at once,
  `learned::add_own_line`, history `ai_added` by `ppm`), or a skill's `references/ppm-lessons.md` when SKILL.md already
  points there. Never the project's rules. A full place, a change waiting on the layer or a changed file leaves it for
  the daily card.
- Each one is in the ledger as `by: auto` with Undo, on the day's card (shown even with `daily_card` off) and on the
  line under its chat ("PPM learned: … · Undo"). Deleting, editing or merging lessons always goes through a card.
