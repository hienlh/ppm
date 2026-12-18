# Review — ppm/371 background wake (ab984afc8..222961baf)

Read-only review (git + file reads, no builds). Every finding below was checked against the code at the line given.

## TL;DR

- No lock-order inversion, no lock held across `.await`, no Send problem found. `wake_blocker` takes state → preview → cards, the same order as `suggestion_live` (socket.rs:565-576) and the card paths.
- Mechanism 1 (idle_output / cut follow-up → system note) is sound. Two small gaps: one clear runs too wide, and a wake goes out with an empty task list.
- Mechanisms 2 and 3 have two real bugs:
  - wait-chain wakes ignore a stopped or failed turn;
  - the manager's "told once" finding is lost whenever the manager is busy.
- Mechanisms 2 and 3 also have three behaviour risks: a stall wake after a user-typed turn, a told→nudge→wake cycle with no end, and wait-chain false positives.

## High

### H1. Wait chain wakes a chat the user stopped, or whose turn failed
- `tasks/child_alerts/runner.rs:109` passes only `turn_still_running` to `WaitChains::turn_ended`. `wait_chains.rs:90-95` records the time and nothing else, and `due` (`wait_chains.rs:115-159`) has no stopped/failed check. Nothing in `chat_facts` / `wake_blocker` (`socket.rs:539-561`) flags a stopped turn either.
- Scenario: manager A sends B "do X and report back". The user watches B go wrong and presses Stop. 15 minutes later PPM sends B "[PPM] … wait chain …", which starts a turn and undoes the user's stop. The same happens after a failed turn (for example the account is at its cap): the wake re-runs it.
- Fix: make `WaitChains` remember the outcome of B's last turn end (as `StallWakes::turn_ended` does with `stopped || failed`). In `due`, drop the edge when B's last turn was stopped or failed.

### H2. The manager's "told once" for a stall or wait chain is lost when the manager is busy
- `runner.rs:206` and `runner.rs:217` return a `Stalled` / `WaitChain` finding only on the tick that settles it: `told = true` is set at `stall_wakes.rs:187-189`, and the edge is removed at `wait_chains.rs:155-157`.
- If `teller.tell` gets `WakeOutcome::Busy` or `Failed` (`teller.rs:59-63`), it only bumps `retry`. On the next tick that finding is no longer in `findings`, so `teller.retry.retain(...)` (`runner.rs:161`) drops it.
- The `MAX_BUSY_TRIES` card fallback is never reached. `alerts.rs` (the new `Stalled | WaitChain => {}` arm) confirms nothing else keeps it.
- Scenario: a child stalls twice while the manager is mid-turn, which is the common case. The manager never hears about it, and the stall watch for that child is already `told`, so it goes silent.
- Fix: keep the own-wake findings that have not been told yet in `OwnWakes`, and re-emit them each tick until `on_told` sees them. Then they also get the busy-tries card fallback.

## Medium

### M1. Stall wake after a turn the user typed, when the chat has an In-progress task
- `stall_wakes.rs:181-184`: the `by_user` / parent / schedule filter applies only to `promise`. `active_task` alone makes the chat "on duty", whatever started the turn.
- Scenario: the user chats in the working session of an In-progress task. The AI ends with a plain-text question ("Option A or B?"), and the user steps away for 10 minutes. PPM wakes the chat with "check on that work … report to the chat that gave you the work". The AI may then pick an option itself or ping the manager.
- After 2 wakes the owner or manager is told the chat "stalled".
- Fix: skip when `by_user(watch.origin)`, or at least when the final text ends with a question.

### M2. Told → owner nudges → the count starts again: a cycle with no end
- `stall_wakes.rs:131-140`: any non-stall message resets `streak = 0` and `told = false`.
- The owner note PPM itself sends (`runner.rs`, the `TellOwner` / parent branch) tells the parent to "nudge it with send_to_session". That nudge is a non-stall message, so it re-arms 2 more stall wakes.
- Scenario: a child blocked on a hung Mac build. Each cycle is 2 stall wakes + 1 owner note + 1 nudge, about every 25-30 minutes, all night. Each wake re-reads the chat's large cached context.
- Fix: a per-chat daily cap (for example `told` survives messages from the parent for N hours), or count the resets.

### M3. Wait-chain false positives
- `collab/send.rs:546` calls `chat_message_sent` even on the `collab_waits.settle` early return (`send.rs:472-477`), which is B answering A's `wait: true`.
- `WaitChains::sent` removes A→B, but if B's reply "asks" (any line ending in `?`, "let me know", "reply", even the word `send_to_session`; `wait_chains.rs:27-32`), it opens a B→A edge.
- A received the answer inside its running turn, so no `UserMessage(A)` closes that edge. 15 minutes after A's turn ends, PPM wakes the manager A: "B is waiting for your answer".
- The same happens for any child report that ends "…want me to merge?" which the manager handles without writing back.
- Fix: do not open an edge on the settle path, and tighten the pattern.

### M4. The promise pattern is broad for chats that have a parent
- `stall_wakes.rs:53-57`: `(is|are) running` ("the dev server is running at :5173"), `waiting (for|on)` ("waiting for your decision") and `will (continue|proceed)` all match ordinary end-of-work summaries.
- Scenario: a child finishes, says "the server is running at…", and gets 2 stall wakes, after which its owner is told it stalled.

## Low

### L1. `task_ends.clear()` at a notification turn's result drops ends that arrived during that turn
- `socket.rs:8109` clears the whole list, including a task Y whose `task_notification` arrived inside the notification turn (recorded at `socket.rs:7412-7414`).
- If the CLI then opens its own follow-up for Y after `result`, it is parked → `idle_output` → the wake says "PPM did not hear which task it was". This is the same race as on 17/12, one level deeper.
- Fix: clear only the ends noted before this notification turn started (snapshot their count or ids at `socket.rs:7460`).

### L2. `idle_output` with no recorded task end still wakes, with a wrong reason
- `socket.rs:8669` wakes on every `idle_output`. With empty `ends`, the text says "a background task you started ended…" (`background_wake.rs:179-183`).
- Other self-opened CLI turns (the CLI's own cron / scheduled wake-up, a stray `control_request`) now produce a misleading note where before nothing was sent.
- Fix: wake only when `ends` is non-empty, or word the note neutrally.

### L3. The "schedule" blocker counts any enabled session schedule
- `target.rs:137-139` does not check whether the schedule is due soon. The design says "due within the window".
- A chat with a daily recurring schedule is never stall-woken.

### L4. Codex memory waits may be missed
- `mod.rs` `chat_facts` checks `memory_waits.is_waiting(session_id)` with the resolved (canonical) id only.
- The idle release checks both the raw and the canonical id (`socket.rs:1762-1769`). A Codex chat in `memory_wait` can be stall-woken.

### L5. A steered turn does not clear `task_ends`
- `socket.rs:7375` and `socket.rs:8182` start turns from steered messages without the `run` clear (`socket.rs:8397-8398`).
- Ends from before the steered message stay, and a later note can list tasks that were already answered.

### L6. Capped path and debts are uneven
- `wake_for_task_ends` (capped branch, about `socket.rs:8588-8591`) calls `background_task_ended` again for ends the turn loop already reported (`socket.rs:7417-7420`).
- Ends noted while the CLI was parked (`socket.rs:8675-8678`) were never reported. So some ends get a double debt and others none.

### L7. Smaller points
- `background_snapshot` passes `p.live_tasks` (CLI `description` text) to the Assistant without redaction, while shell commands go through `redact_log_text` (`socket.rs:1806-1833`).
- The hourly cap counts from the 100-entry server-wide log (`background_wake.rs:241-257`). A burst of memory or stall records can push a chat's background records out within the hour, so the cap counts too few.

## Checked, no issue

- Lock order: state → preview → cards in `wake_blocker` and `background_snapshot`. The Chats map lock is released before handle locks. The runner's `wakes` std mutex is never held across `.await` (`own_wakes` scopes it), and no caller holds chat locks when entering `on_send` / `on_event`.
- `wake_for_task_ends` takes `task_ends` under the preview lock, then spawns. `deliver_system_note` uses the raw `self.id` (correct for the handle map key `{project}/{id}`). The cap and log use the canonical id consistently.
- `notification_turn` is set together with `ended = false` (`socket.rs:7460`), so the release_idle cut path (`socket.rs:7005`) covers the follow-up case. `release_idle` with background work comes only from pick changes (`socket.rs:1878`), not from memory pressure.
- Settings validation agrees across `prepare.rs`, `settings_config.rs`, `wake_settings.rs` and `chat-wakes.ts` (0..=1440, whole numbers).

## Unresolved questions

- Does any PPM path deliver a child's final answer to its parent other than `send_to_session`? If so, M3 also fires after real answers.
- Is M1 intended, so that a task chat the user is talking to can be stall-woken?

**Status:** DONE_WITH_CONCERNS
**Summary:** Mechanism 1 and the tool are sound, with only small gaps in how `task_ends` is cleared. Fix two real bugs before merge: wait chains wake stopped or failed chats (H1), and the manager's stall/wait-chain finding is lost when the manager is busy (H2). Three behaviour risks (M1-M3) need a decision.
