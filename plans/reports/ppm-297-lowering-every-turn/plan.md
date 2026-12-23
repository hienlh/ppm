# ppm/297 v2: a permission lowering holds from the moment it is picked, for every turn that starts or runs after it

Plan only (night of 24/12). Base 8e04cc73. Reproduction: branch p297-n1224, tests `p297_*` at the end of
`chat/live_mode_tests.rs`, log `~/.cache/ppm297/probe.log` (this machine). Results are in the table at the end; what is not in it was only read.

## Cause
1. **A turn prefers its message's mode to a later pick** (Codex 8799, Antigravity 10162, Claude 6218; lines of 8e04cc73). A person's message
   has its mode applied when it is received (4595-4607), so every pick after that is newer. A message queued in Bypass still runs in Bypass
   after a lowering, and `store_mode` saves Bypass for the chat again.
2. **`store_mode` runs late.** In Codex (8917) after the app-server is open and the thread resumed, in Antigravity (9726) after the turn's
   first reads. What was picked meanwhile is written over.
3. **Codex: a pick equal to the previous turn's mode is dropped.** `target_mode` (2919) still answers the previous turn's mode until 8802, so the
   pick counts as already in force and no command goes to the actor.
4. **Antigravity: a running turn never hears of a pick.** `follow_mode_live` answers `None`; the turn decides by `live.permission_mode`, set
   once (10359). `agy` has no Bypass of its own (`acp_mode_for`: `default`), it asks PPM each time, so from Bypass the lowering is PPM's own.

## Change
**A. One rule for all three: the newest of the message and the picks.** `put_mode_in_force` counts picks on the chat (`mode_picks`);
`submit` stamps the count on the message; a new `Turn::mode_of(&msg)` answers the message's mode while the count is unchanged and the chat's
own (`state`) otherwise. Claude, Codex and Antigravity read their mode only there. A `_providerContinue` after a mode stop is submitted after
its pick, so it keeps its mode. The Assistant's own policy is untouched: it is decided after this, as now.
**B, C. Stored once, first, and by the same rule.** `mode_of` + `store_mode` + `preview.live_mode` become one step at the head of the turn, before
any CLI is opened. `store_mode` writes only when the message's mode is the one used, and inside the transaction checks the count again under
the state lock; `apply_permission_mode` writes the row, then the state, then counts. Last writer: the pick. The tests read both.
**D.** `_collabExpectedMode` is checked against `mode_of` before anything is stored, so a refused delivery changes nothing.
**E. Antigravity.** Each `session/request_permission` is judged in the stricter of the turn's mode and the chat's (`rank`, moved out of
`LiveMode::judged` into one shared function). Where `agy` itself must change (to Plan, or from Accept edits), the turn's loop sends
`session/set_mode`, also for a pick that landed while `agy` started, and sets `live.mode_id` only on success. **Whether `agy` takes it inside a
running prompt is not known**; until it is measured, that case stops the turn (`session/cancel`) and goes on in the new mode with
`continue_message`, as Codex does.
**F. The answer is true.** `follow_mode_live` answers for Antigravity: `NextToolCall` for a lowering judged by PPM, `SafePoint` when the turn
is stopped for it; no restart is marked, so the warm `agy` is kept. A raise answers `after-turn`, as today, and still restarts nothing early.
**G.** A card already open stays open; no pick answers one.
**H. Schedules.** `schedules/providers.rs:503` fixes `bypass` for an Antigravity schedule's whole run, and its `agy` is not the chat's: no pick
reaches it. Same for `drive_codex`, which declines every request, so a lowering matters there only for its sandbox. Proposal: its own task,
"lowering a chat does not reach a prompt schedule's turn"; the run uses the schedule's mode, which the user set on the schedule.

## Tests (red first)
The five `p297_*` tests, plus:
- the queued message for each provider raised instead of lowered (the pick wins as well);
- the message sent after the pick wins over it;
- Codex: previous turn in Ask, Bypass message, lowered before the turn reads its mode (needs a hold at the head of the turn, as
  `hold_test_after_idle`);
- the row and the open chat agree after each of them;
- Antigravity: Bypass, Ask, Bypass inside one turn ends with no card for the last call; to Plan and from Accept edits; an unattended turn is
  refused, not left on a card;
- a refused `_collabExpectedMode` delivery stores nothing;
- an extension-bound chat and an Assistant chat are unchanged;
- `an_antigravity_chat_lowered_mid_turn_asks_in_the_turn_after` now asserts the opposite of the wish ("the running turn keeps its mode"): it
  changes with this task.
- Real `agy`, signed in: the running turn, and `session/set_mode` inside a prompt.

## Needs
Antigravity signed in for the last line only. ppm/190 and ppm/295 are in the base.

## Conditions of the gate (approved 24/12, conditions for the code review; they win over the text above)
1. **Order of a pick**: state and count change together under the one lock, *before* the pick's row is written (the plan above said row,
   state, count, which lets `store_mode` write Bypass between the row and the count). `store_mode` then either sees the new count and skips,
   or ran first and the pick's row is last. A row write that fails: an error to the user, and a lowering stays in force in memory. Test: a
   hold between the two steps.
2. **The stamp is taken at receipt**, before the message's mode is applied (4595-4607), not in `submit`: there are awaits between the two, and
   a pick landing there would lose to an older message.
3. **A message's own mode is not a pick.** `put_mode_in_force` also runs at receipt (`ModeAnnounce::Silent`). Only the picker,
   `session_set_mode`, `ppm chat mode` and `bootstrap/choices.rs` count. Test: Plan queued, then Bypass queued, each runs in its own mode.
4. **A message without a stamp**: say what it gets for internal turns with a mode of their own (`internal_turn.rs:57`), `_providerContinue`,
   schedules and extension turns, one line each, with a test for one of them.
5. **Antigravity `session/cancel`** only at a safe point (no tool call running), at most one continue per pick, none after the user's Stop or
   when a queued message goes on already, as Codex does.
6. Causes 2 and 3: red test first; one that stays green takes its part out of the change.
- Review needs: the red logs (causes 2 and 3 included), full suite, `p8-permission-policy` by EXIT, the search for existing code, the `p297_*`
  tests on the result merged with ppm/285, 292 and 304 (all touch the head or the end of a turn in `socket.rs`), and the merge order.
- The test with a signed-in `agy` may stay open if the report says so and the fallback is what ships.

## Task to open beside it (H)
"Lowering a chat's mode does not reach the turn of a prompt schedule that runs in it: an Antigravity schedule runs its whole turn in Bypass
(`schedules/providers.rs:503`) and a Codex one keeps its sandbox. Decide whether a pick in the chat should reach a schedule's turn, or the screen
should say that it does not."

## Reproduction

Run on 8e04cc73, 24/12 02:28-02:33, `probe.log`: 1 passed, 4 failed. Each chat is lowered from Bypass to Ask; "wanted" is a card or an asking policy,
and Ask in the row and in the chat.

| Test | Seen on 8e04cc73 | Cause |
| --- | --- | --- |
| Claude, a message queued in Bypass, then lowered | the command ran, no card; row and chat back at Bypass | 1 |
| Codex, the same | `approvalPolicy: never`, `danger-full-access`; row and chat back at Bypass | 1 |
| Antigravity, the same | no card; row and chat back at Bypass | 1 |
| Antigravity, lowered inside a running turn | no card for the next call; row and chat say Ask | 4 |
| Codex, lowered while its app-server starts (turn in Bypass, chat in Bypass) | **passes**: the pick reaches the actor and is kept | - |

Not reproduced, only read in the code: causes 2 and 3 (a pick lost because `store_mode` writes over it, or because it equals the previous
turn's mode). The passing test does not cover them: it needs a hold before the turn reads its mode. The red tests for them come first; if they
stay green, B's early store and C drop out of the change.
