# ppm/297: a mode picked for a chat holds for every turn after it

Branch `p297-code-n1224`, on a trial merge of ppm/285, 292 and 304 (`0ea4922ed`, not for main). Merge order: 285, 292, 304, then this.
The plan and the gate's six conditions: `plan.md` beside this file.

## What changed
- `Handle::set_mode` is the one place the open chat's mode changes: mode and count (`mode_rev`) together, under the lock. `mode_pick` holds the
  newest *picked* mode. A message's own mode (`ModeAnnounce::Message`) is counted but is no pick.
- `Turn::take_mode` decides a turn's mode once, at its head, for all four providers: the message's own, unless a mode was picked after the message
  came in. It then stores the row, unless the mode changed meanwhile.
- `apply_permission_mode` changes the open chat first, then writes the row while its count is still the newest. A row that cannot be written is an
  error; a raise is then taken back, a lowering stays for the open chat.
- Antigravity: PPM judges each call by the stricter of the turn's and the chat's mode. Only where `agy` itself must change (to Plan, or out of
  Accept edits) the turn is cancelled between two tool calls and the chat goes on in the new mode.
  A call PPM allowed counts as running until `agy` says it has ended, reported or not. A message for the running turn (`next`, Send now) that
  comes while the turn stops opens the turn after it.
- To know: a raise picked inside an Antigravity turn waits for the next turn. Smart picked inside a Bypass one asks about file edits too, until
  that turn ends, because `agy` still runs in the mode it started in.

## Messages that bring no stamp from a tab (condition 4)
| Message | What it gets |
| --- | --- |
| A turn of PPM's own with a mode (`internal_turn.rs`) | stamped as it enters the queue (`Handle::submit`): its mode, unless one is picked while it waits |
| Schedule, another chat, extension | the same stamp; most name no mode and run in the chat's |
| `_providerContinue` | names no mode: the chat's mode when it starts |
| The CLI's own turn | the mode that CLI is in; nothing is stored |

## Searched for existing code
`mode_rev`, `mode_pick`, `stricter`, `rank`, `generation`, `epoch`, `expected_mode`: `permission_mode::rank` and `is_mode_raise` are reused, and
`Modes::judged` (`live_mode.rs`) now calls the new `stricter` instead of holding its own copy. `CANCEL_GRACE_MS`, `decline_owned`, `at_safe_point`
and `continue_message` serve the Antigravity stop as they serve Codex's. The one test hold there was (`hold_test_after_idle`) now takes a place.

## Not verified
- A signed-in `agy`: the tests use a stand-in that speaks its protocol. What ships if it does not end a cancelled turn is the fallback: after the
  grace time PPM starts it again and goes on in the new mode (`a_stop_after_the_mode_stop_…`).
- Whether the real `agy` names a call alike in `request_permission` and `tool_call_update`, and always reports its end. If not, the turn reaches no
  safe point and `agy` itself takes the new mode with the next turn. PPM still judges every request by the stricter mode, so this is late, not looser.

## Red first
The new tests on the old code (the trial merge without this change, with the same test holds put at the same places): 13 red, 3 green. Red for each
cause of the plan: 1 (a waiting message, all three providers), 2 (a turn's row over the pick's, seen on Antigravity; the Codex half of that test was
green before and only guards), 3 (a pick that equals the last turn's mode), 4 (a running Antigravity turn). The three green ones guard what already worked: a pick while Codex starts, two
waiting messages each in their own mode, an Antigravity turn back in its own mode.

The two tests of the review's findings, on the code before their fix: a call PPM had allowed was cancelled while it ran (case Bypass), and a message
for the running turn went into the turn that was about to stop (case `next`, waiting for a tool call). Each test stops at its first red case, so the
others (a card allowed by hand; Send now; a turn cancelled already) were not seen red on their own.

## Merging
After the real merges in the order 285, 292, 304, 297, `git diff <result> 5d1c110a -- ppm-server` must be empty. Then the full suite and the twelve
contract suites run on 5d1c110a hold for the result; with anything else in `ppm-server`, run them again.
