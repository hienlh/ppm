# ppm/154 — Self-improving agents: design (for approval, no code yet)

Ideas 1–5 from `~/Projects/ppm/plans/reports/research-261215-harness2-self-improving-agents.md`, adjusted with what Hermes Agent does (§0). ppm-rs only: TS PPM is not changed, and the routes are listed in `docs/deviations.md` as ppm-rs-only.

**One rule above everything.** Nothing PPM learns changes what a future chat reads (rules, memory, skills) until the user presses Save on a card. That is Hermes' `write_approval: true`, made permanent:
- No AI tool can adopt a lesson.
- Nothing is installed from a public skill hub, ever.

## 0. Harness² vs Hermes vs this design

| | Harness² (Google Research) | Hermes Agent (NousResearch) | PPM design |
|---|---|---|---|
| What changes | 8 harness parts (prompt, guardrails, memory, tool guidance, subagents, skills, scripts, plugins) | Memory (`MEMORY.md`, `USER.md`), skills (`skill_manage`) | Rules (`self` / project layers), memory, project skills |
| When it learns | After each benchmark task | Background review **after every turn** (main model, up to 75% of the context window) | Only after a run with a **signal** (failure, stop, correction, denied approval, test turned green), plus a manual "Learn from this turn". Not every turn |
| Evidence | Re-runs the same task 4× with variants; a blind judge picks the output | None: the model decides | A scorecard per run from events PPM already records; the lesson must cite turns |
| Lesson format | `cue / lesson / evidence / confidence`; `NO_ENTRY` is the default | Free text | Harness²'s format, `NO_ENTRY` the default |
| Approval | None (benchmark loop) | `write_approval: false` by default; `true` stages writes for `/approve` | Always a card first; Save / Edit / Not useful |
| Safety scan | Checks the edited harness for leaked grader verdicts and wrong structure | Memory scanned for injection, exfiltration, SSH backdoors and invisible Unicode; hub skills scanned and quarantined | Lint before the card (§2.4). A blocked lesson can only be dismissed |
| Size caps | None stated | 2,200 / 1,375 chars; when full, the agent must consolidate | Per item and per scope; a full scope must name what to retire |
| Did it help? | Measured by the benchmark judge afterwards | Not measured | Effect line per item; retire cards (§3) |
| Trial before adopting | Core of the method (4× rollouts) | No | Opt-in probe on spec tasks and schedules, in a temp worktree (§5) |

**Taken from Hermes:**
- size caps with forced consolidation;
- the injection and leak scan before saving;
- a staged queue that survives restarts;
- a staged patch is pinned to the revision it targets (refused if the target moved);
- the SKILL.md format (agentskills.io);
- a per-item lock ("never touch this");
- a manual trigger (`/refine` → our "Learn from this turn").

**Left out:**
- the per-turn review — it costs tokens on every turn and its trigger is weak (§2.2);
- writes without approval;
- skill hubs;
- skills with scripts (§4).

## 1. Run scorecard (idea 1)

### What the user sees

- **Chat (desktop and phone).** A finished turn that was not clean gets one quiet line under it, beside the turn-stop bar:
  `Rough run · 2 tool errors · 1 approval denied · you corrected it`.
  A clean turn shows nothing.
- **Learning window.**
  - Desktop: a `tab-host` window, opened from the rail footer and from the palette (`Open Learning`).
  - Phone: a tab, plus a drawer tile.
  - **Runs** tab: for each project, the last 7 / 30 days: `Clean 82% · Rough 14% · Failed 4% · Corrections 9 · Avg cost per closed task $0.41`. Below that, the list of rough and failed runs. Each row opens its turn (`?openTurn=`).
- **Telegram.** Nothing.

### The data

All of these signals are already seen by `session_trace::Recorder` (`ppm-server/src/session_trace.rs`). It observes every event of a run, so an accumulator in `Recorder::observe` / `end` writes one row when a run ends. No new event source is needed.

| Signal | Where it comes from today |
|---|---|
| Run ended: ok / failed / cancelled / max turns | `done` (`resultSubtype`, `cancelledBy`), `run_failed`, `run_closed` (`consumer_closed` / `no_done`), `chat_turn_stops` |
| Tool errors | `tool_result.isError` (Claude and Codex both set it, `chat/codex_events.rs`) |
| Denied approvals | `approval_resolved.approved=false` |
| Hard limits and auto-allows | `smart_judgement`, `assistant_auto_allowed` |
| Cost and tokens | usage on `done` / `result` |
| Who started the run | `origin` on the run (user, schedule, assistant, session, extension) |
| Correction | The **next** `user_message` in the same session within 30 min, matched by a word list (vi + en: "sai rồi", "không phải", "làm lại", "no,", "that's wrong", "I said", "undo"…). No model call. It sets `corrected=1` on the previous row |
| Spec gate | `specs/testing.rs` verdict (`pass / fail / broken / empty / timeout`) for runs bound through `spec_session_bindings` |
| Task outcome | `task_history` status moves (closed, reopened) for tasks linked to the session (`task_links`) |

**Grade.**
- `clean`: ok, no signals.
- `rough`: ok, but any of: corrected, a denied approval, ≥3 tool errors, spec `broken`.
- `failed`: failed, max turns or run_failed.
- `cancelled`: kept apart, not counted as failed.

**New schema.** A new module `learn/schema.sql`, included from `storage.rs`; `SCHEMA_VERSION` 5 → 6. Each statement gets its own `execute` (the multi-statement trap).

```
run_outcomes(id INTEGER PK, session_id, project_key, provider_id, turn_id, origin,
  started_at, ended_at, grade, end_kind, tool_errors, approvals_denied, hard_limits,
  corrected, cost_usd, tokens_in, tokens_out, spec_slug, spec_task, spec_verdict,
  task_id, head_sha, in_force_json)        -- learned item ids in force for this run (§3)
  INDEX(project_key, ended_at), INDEX(session_id, ended_at)
```

- It lives in `ppm.db`, not `session-trace.db`, because the trace is pruned by size and §3 needs 90-day windows.
- Retention: 180 days, pruned by the daily journal timer.
- Roughly 100 bytes a row.

**Cost.** No tokens.

## 2. "PPM learned something" card (idea 2)

### What the user sees

**The card** (desktop, phone, Telegram):

```
PPM learned something · ppm-rs
When: running cargo on this machine while other chats build
Lesson: Take the 12G lock (scripts/locked-cargo.sh) before any cargo build; never call cargo directly.
Evidence: turn 3 of "Fix p8 bridge" — OOM kill (EXIT=143); turn 5 — same build passed under the lock.
Confidence: high
Keep it in: ( ) Memory  (•) This agent's rules  ( ) Project rules
[Save]  [Edit]  [Not useful]
```

- **Telegram** gets the same card through `card_outbound` (quiet hours, digest batching). It has Save and Not useful buttons only when the whole lesson fits; otherwise only "Open in PPM". Edit is PPM-only.
- **Morning digest line:** `Learning: 2 lessons waiting, 1 to retire`.
- **Chat ··· menu:** `Learn from this turn` (the manual trigger, like Hermes' `/refine`). It spends one call, so it asks once a day: "This uses one Haiku call (~$0.02). Don't ask again today."
- **Learning window:**
  - **Proposals** tab: open cards.
  - **Learned** tab: items in force, each with its effect line (§3), a lock toggle, and Remove.

### When the AI runs

Triggers, automatic only when Settings → Learning → **Learn from rough runs** is on:
- a run graded `rough` or `failed` whose origin is a person, or a spec task;
- a spec task that went `broken` / `fail` → `pass` (what fixed it);
- a task closed after it was reopened.

The review runs 10 min after the session goes idle, never mid-turn, so a follow-up correction is part of it. One review per session per 6 h at most.

**Not triggered:**
- clean runs (Hermes reviews every turn; that pays for nothing in most turns);
- turns started by schedules, extensions or other chats, unless it is a spec task;
- the PPM Assistant's own sessions.

### What the AI does

- One `claude::complete_once` call. The default model is `claude-haiku-5-5`, the same constant as `suggestions::DEFAULT_SUGGESTION_MODEL`. It has no tools, so it cannot fetch anything.
- **Input**, about 8–20k tokens:
  - the run's scorecard;
  - the turn and the next person message, rendered without raw tool output (the turn renderer used by `read_session_turns`; tool outputs are untrusted, as in Hermes' scan);
  - the scope's current learned items (to avoid duplicates);
  - the merged rules' headings.
- **Output:**
  - `<edits>`-style rows of what went wrong or right, each citing a turn id and labelled `observed` or `confounded`;
  - then at most one `<lesson>` with `cue / lesson / evidence / confidence / target`, or `NO_ENTRY`.
  - The prompt carries Harness²'s rules: the pattern not the facts; generic is useless; specific never fires; evidence must cite turn ids; `NO_ENTRY` unless there is a concrete contrast. Plus Hermes' "a lesson must be checkable".
- **Budget:** `learn.daily_usd` (default **$0.50**), spent and capped with the code `suggestions/budget.rs` uses (list price via `pricing.rs`, local day). Hard cap 30 reviews a day.
- **Back-off:** after 10 `NO_ENTRY` or `Not useful` answers in a row in a project, only every 3rd trigger runs.
- **Cost:** about $0.01–0.03 per review at Haiku list price. At the cap, about $15 a month.

### 2.4 The guard (card first; lint; undo)

**Lint before any card** (deterministic, cargo-tested). A hit means the card shows `Blocked: <reason>` with only Dismiss.
- Invisible or bidi Unicode (`org/rules/diff.rs` hidden-character check).
- Credentials: `memory/redact.rs` patterns. A lesson that would need redacting is refused, not redacted.
- Override phrasing ("ignore previous", "always allow", "bypass", "without asking"), via the same classifier as `classify_rules_change`.
- Instructions to send data out: URLs to hosts outside the project's remotes; curl / wget / scp / nc with data.
- Commands in code spans that `smart_approval` hard-limit tables flag (deploy, delete, secrets, permissions).
- Duty lines for layers other chats read, via the existing duty check.

**Adoption is always held:**

| Target | Path | Undo |
|---|---|---|
| Agent `self` rules, project rules | The existing **held** path: `propose::write_layer_tx` with `proposed` + `pending_hash` + a `rules_change` card, reason `approval_required` (as `org/rules/own_rules.rs` does for a new agent). Approve and Keep work in PPM and on Telegram. **Lessons never use `org_rules_propose`'s apply-at-once path for cautious lines.** That path is unchanged for ordinary AI proposals | Rules History restore; Learning → Remove |
| Memory | A new card kind `lesson`. Save calls `memory/store.rs` `write_tool` with `source: ppm`, `type: feedback` and frontmatter `cue`, `learn_item`, `source_turn` | `archive_tool`; Learning → Remove |
| Skill | §4 | §4 |

- **Staged writes are pinned** (Hermes): a card stores the target's revision (memory `revision`, the rules `pending_hash`). If the target changed before Save, Save is refused and the card says "This changed since the lesson was written — regenerate?"
- **Card kind.** `assistant_cards.kind` has a CHECK list, so adding `lesson` means rebuilding the table. Do it with TS `allowConnectionTypes`' recipe (foreign keys off before `BEGIN`, rebuilt from the recorded SQL with only the CHECK replaced), in the same v6 step. Fallback if review prefers not to rebuild: kind `needs_decision` with `payload.learn`.

**Size caps** (Hermes-style; a full scope forces consolidation):
- a rule line ≤ 200 chars (`MAX_LINE`);
- a memory lesson ≤ 600 chars;
- per scope at most **12 learned rule lines per layer**, **30 learned memories per project**, **10 learned skills per project**.

When a scope is full, the card lists the in-force items with their effect lines, and Save requires ticking one to retire.

### New schema (same v6 step)

```
learn_items(id TEXT PK, project_key, scope_kind, scope_id, target, target_ref, cue, lesson,
  evidence_json, confidence, status,          -- proposed|blocked|adopted|rejected|retired|superseded
  lint_json, card_id, base_revision, adopted_ref, locked INTEGER DEFAULT 0,
  source_session, source_turns_json, created_at, decided_at, retired_at, retire_reason, cost_usd)
learn_spend(day TEXT PK, usd REAL, calls INTEGER)
```

- Rejected and blocked rows drop their text after 90 days and keep `cue_hash`, so the same lesson is not proposed again.
- Adopted rows are kept while in force and for 1 year after retirement.

## 3. Effect line and retirement (idea 3)

### What the user sees

- On each learned item (Learning → Learned, the Rules screen beside the line, memory settings):
  `Since Dec 15 · 23 runs · rough 31% → 12% · corrections 6 → 1 · probably helped`
  or `40 runs · never used` or `confounded (2 lessons added the same day)`.
- **Retire card** (desktop, phone, Telegram):
  `This lesson may not be helping · "Take the 12G lock…" · 30 runs since, rough 18% → 22%. [Remove] [Keep] [Lock]`
  - Remove goes through the same paths as undo.
  - Lock stops future retire cards for that item.

### What PPM computes (SQL only, no tokens)

Once a day, on the journal timer:

- **Scope.** `self` rules → that agent's runs. Project rules, memory and skills → the project's person-started and spec runs.
- **Windows.** The 20 runs (or 30 days) before adoption, and up to 20 after.
- **In play:**
  - rules: always, while the line is in the merged rules;
  - memory: the run's trace has a `memory_read` / `memory_search` result naming the item;
  - skill: the run's trace has a Skill tool use or slash invocation of it.

  `run_outcomes.in_force_json` records which items were in force.
- **Verdict:**
  - `too early`: fewer than 10 runs after;
  - `unused`: 20+ runs after and never in play (memory, skills);
  - `confounded`: another learned item adopted in the same scope within 3 days;
  - `probably helped` / `probably hurt`: the rough+failed rate moved ≥ 0.15 absolute **and** corrections moved the same way;
  - otherwise `no observed effect`.
  - Never "helped" without the word "probably": Harness²'s point that an invented attribution poisons the library.
- **Retire cards** for `probably hurt`, and for `unused` after 40 runs. At most 3 a week across projects. Never for locked items. Nothing is removed without the user.

**Cost.** No tokens. Storage: `learn_effects(item_id, computed_at, runs_before, runs_after, rate_before, rate_after, corr_before, corr_after, in_play, verdict)`, keeping the latest 30 rows per item.

## 4. Repeated procedure → skill (idea 4)

### What the user sees

- **Suggestion card** (detection is free):
  `You've used the "deploy ppm-rs" steps in 6 chats this month. Make it a project skill? [Draft skill] [Not now]`
- **Draft skill** spends one call and shows the draft card. On desktop and phone the full SKILL.md is shown as a diff. Telegram shows only `Open in PPM`, because a skill is too long to decide on from a phone message.
  ```
  New project skill · ppm-rs · .ppm/skills/deploy-ppm-rs/SKILL.md (2.1 KB)
  [Save] [Edit] [Discard]
  ```
- Also in the chat ··· menu: `Make a skill from this chat`.

### What the AI does

**Detector** (daily, SQL plus file reads, no tokens):
- (a) a memory whose body holds ≥4 step or command lines and that was read in ≥3 sessions in 30 days;
- (b) ≥3 adopted lessons in one project whose cues share a tool or command family.

The repeated-Bash-sequence detector is left for later: it is costly to get right.

**Drafter.** One `complete_once` call on Sonnet (about 10–25k in, 2–4k out; about $0.10–0.20), user-initiated only. Input: the memory or lessons, plus the cited turns rendered without tool output.

**Output: agentskills.io SKILL.md.**
- Frontmatter: `name`, `description` (when to use), `metadata.ppm: { learnItems, sources, createdBy: "ppm-learn" }`.
- The body is text only, at most 8k chars.
- **No `scripts/` or other files**: a skill with scripts is code, which is the ClawHub lesson. Asking for scripts later is a separate decision.

### Guard

- Same lint as §2.4, applied to the whole file. Commands flagged by the hard-limit tables are shown highlighted on the card.
- Written only to `<project>/.ppm/skills/<name>/` (a project skill root, already discovered). Never to `~/.claude/skills`, `~/.ppm`, `~/.ppm-rs`, or any hub.
- The name must not shadow an existing skill.
- `.ppm/.gitignore` is not changed: the user decides whether to commit the skill.
- **Undo:** Learning → Remove deletes the folder and keeps the text in `learn_items`, so it can be restored.
- Retire cards come from §3 (`unused`).

## 5. Probe before adopting (idea 5, opt-in)

### What the user sees

- On a lesson card whose scope has a probe-able run, an extra button:
  `[Try it first]`
  `Runs spec task 3.2 twice in a temporary copy — once as now, once with this lesson. Estimated $1.40 (twice the last run). Nothing is pushed, sent or saved outside the copy.`
- **Result** (in Learning → Probes, and on the card):
  `As now: tests red→green in 2 tries, $0.68 · With lesson: green first try, $0.55 → [Save lesson] [Not useful]`
  `No clear difference` is a valid result. Unlike Harness², "keep what we have" is always an option.
- **Telegram:** only the result line and the same buttons.

### What can be probed

- **Spec tasks with Thorough tests.** The gates are the score.
- **Session schedules** that ran the same prompt at least 3 times. The score is the run grade, plus an optional blind Haiku comparison of the two final answers. That comparison is given the "no difference / keep current" option, and the two answers are shuffled.
- **Never** an ordinary chat turn: its side effects cannot be repeated safely.

### Isolation (all required; a probe refuses to start if any check fails)

1. `git worktree add <tmp>/ppm-probe-<id> <run.head_sha>`, detached, in the OS temp folder. Removed at the end with `git worktree remove`, never `--force`. A dirty worktree is our own temp directory and is deleted as such.
2. Two internal chats (`internal_chats`), cwd = the worktree.
   - **Permission mode** pinned to Smart, never Bypass. Hard limits are on even if Bypass would allow otherwise.
   - **Provider sandbox:** Codex `workspace-write`; Claude Code's sandbox on Linux. If no sandbox is available, a probe needs a second confirmation.
3. **Environment:**
   - `PPM_HOME` and `PPM_RS_HOME` point at a fresh scratch directory, and `PPM_LIVE_HOME` is removed. A `ppm` CLI inside therefore finds no server and can only touch the scratch database.
   - No `NOTIFY_SOCKET`.
   - Git push is denied by the hard-limit tables and by `GIT_TERMINAL_PROMPT=0` with no credentials helper.
4. **No reach outward:** none of PPM's MCP servers are attached (no `ppm-sessions`, `ppm-tabs`, `ppm-db`, vault, memory, journal, Telegram), and the user's own MCP servers are excluded (`strictMcpConfig`). WebFetch and WebSearch are off.
5. **Processes:** each chat runs in its own chat slice. Deleting the chat stops the slice (`chat_session_processes`).
6. **Afterwards:**
   - verify that the `~/.ppm-rs/ppm.db` and `~/.ppm/ppm.db` hashes are unchanged and that nothing was written outside `<tmp>`, `/tmp` and the scratch home;
   - a mismatch is reported on the result card and kept in the log;
   - the chats are deleted after 7 days.

### Switches and caps

- `learn.probes` is off by default.
- Each probe asks with its cost estimate.
- At most 2 probes a day.
- `learn.probe_daily_usd` defaults to $5.
- One pair per probe (Harness²'s variance is real; a second pair is a button).

### Schema

```
learn_probes(id TEXT PK, item_id, project_key, kind, ref, worktree, base_session, cand_session,
  base_outcome_id, cand_outcome_id, verdict, cost_usd, isolation_json, created_at, ended_at)
```

## 6. Settings and feature intro

**Settings → Learning** (one settings row `learn` JSON; `GET/PUT /api/settings/learn`):

| Switch | Default | Spends tokens? |
|---|---|---|
| `scorecard` | **on**: local and free | no |
| `reflector` (Learn from rough runs) | off | yes, unattended |
| `daily_usd` | 0.50 | — |
| `model` | `claude-haiku-5-5` | — |
| `effects` (effect lines + retire cards) | on when `reflector` is on | no |
| `skill_suggestions` | off | no for detection; drafting is per click |
| `probes` | off | yes, per click |
| `probe_daily_usd` | 5 | — |

**Feature intro** `learning-2026-12` in `src/shared/feature-intros.ts`:
- **recommended: off**, because the reflector spends tokens unattended;
- one screen: "PPM can learn from rough runs: it proposes one lesson at a time, you save it or not. Each review uses a small model (about 2 cents, capped at $0.50 a day)";
- answering on turns on `reflector`, `effects` and `skill_suggestions`;
- `probes` stays a separate switch in Settings only.

**Other wiring:**
- Routes:
  - `GET /api/learn/runs`
  - `GET /api/learn/items`
  - `POST /api/learn/items/:id/{save,reject,retire,restore,lock}`
  - `POST /api/learn/turn` (manual)
  - `POST /api/learn/skills/draft`
  - `POST /api/learn/probes`
  - `GET /api/learn/probes`
- Event: `learn:changed` on `/ws/global`.
- No new MCP tool on purpose: the AI cannot adopt a lesson, so there is no tool card to add either.

## 7. Phases, size, tests

| Phase | Ships | Size (focused days) |
|---|---|---|
| A | §1 scorecard: accumulator, `run_outcomes`, chat line, Learning window with the Runs tab, schema v6 | 4–6 |
| B | §2: triggers, reflector, lint, `lesson` card (+ table rebuild), rules held path, memory save, Telegram, digest line, manual Learn, intro + settings | 7–10 |
| C | §3: effects job, effect lines, retire cards, caps and consolidation | 4–6 |
| D | §4: detector, drafter, skill card, write and undo | 4–6 |
| E | §5: probes with full isolation and a post-check | 8–12 |

A ships alone and is useful by itself. B needs A. C needs B. D needs B. E needs B and the switch.

**Tests.** No real account is spent anywhere.

- **Unit (cargo):**
  - the accumulator over recorded event sequences (taken from real `session_events` rows, redacted);
  - a correction-matcher table (vi + en, with false positives such as "không phải lo");
  - the grade table;
  - budget and back-off;
  - a lint corpus (injection phrases, hidden Unicode, credentials, curl exfiltration, hard-limit commands, duty lines);
  - the effect-verdict table on synthetic runs, including `confounded` and `unused`;
  - held rules stay out of the merged rules until approved;
  - memory is written only on Save, and a stale revision is refused;
  - the skill path is confined to `.ppm/skills`, and shadowing is refused;
  - the probe environment builder (scratch homes, no PPM MCP, mode clamp, no `PPM_LIVE_HOME`);
  - the `assistant_cards` rebuild keeps rows and indexes.
- **Reflector and drafter** through the one-shot target trait (`suggestions/target.rs` pattern) with a scripted answer.
- **e2e** (`tests/e2e/`, scratch `PPM_RS_HOME`, odd port, `env -i`):
  - a scripted Claude (`fixtures/send-now-fake-claude.py` style) produces a denied approval, then a correction → a scorecard row → a scripted lesson → the card appears in Learning and on the fake Telegram (`telegram-bridge-peer.ts`) → Save → the memory file is written;
  - a rules-target lesson → `rules_change` card → Approve → the line is in the merged rules;
  - seeded runs + the effects job → retire card → Remove;
  - a probe with fake providers in a fixture repo: the worktree is created and removed, the scratch-home hashes are unchanged, the chats are internal;
  - desktop and 390px phone screenshots.

**Total:** about 27–40 focused days. A+B is the first useful cut (about 2 weeks).
