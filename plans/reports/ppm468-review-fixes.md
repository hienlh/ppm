# ppm/468: what came of the review (review-ppm468-card-snooze.md)

Reviewed range 888c71c3d..a4b9e4349 by a fresh Opus code-reviewer. Fixes on the branch after it.

| # | Finding | What was done |
|---|---|---|
| 1 | Telegram "Still waiting for you" reminder and the desk still treated a snoozed card as waiting | `bridge.rs` `is_open`: a snoozed card is not waiting (reminder, desk). The relay's own approval/question copies (`approval_cards.rs`) still keep their one reminder and Allow/Deny: left with the approval/question Telegram item QL put for later (ppm/468 next step). |
| 2 | Show now / Undo rang the phone ("Card updated" line) and drew "Reminder you set" on the card | New `Sink::unsnoozed`: copies get their buttons back silently, no line. "⏰ Reminder you set" is now the header of the reminder message only (`card_outbound::REMINDER_HEADER`), never drawn into the card. |
| 3 | A stale event (read before an answer) could ring or put an answered card back on screens | The service re-reads the card right before telling (`card_snooze_service::fresh`) and skips when it changed; the Telegram gate checks the stored row before ringing (`CardOutbound::still_back`). Test: an answered card rings for nothing. |
| 4 | Telegram snoozed past a deadline without asking (every press confirmed) | Only a button drawn as "after expiry" confirms (`CardPress.confirmed`); any other time that slid past the deadline is refused. |
| 5 | The Assistant could snooze past a deadline on its own | `pastDeadline` removed from `card_snooze`; past a deadline is always refused for the Assistant, with words telling the user to do it on the card. Test checks the schema. |
| 6 | A report filed again merged into a hidden snoozed card | Same urgent report filed again: the card comes back and rings (`wake_refiled_urgent`). Any other: stays snoozed, the manager is told until when (`snoozed_note`). Tests. |
| 7 | "Back from a snooze" never wore off | On top for 12 hours (`REMINDER_ON_TOP_MS`, server order and web group), then back in its usual place. Telegram header issue gone with #2. Tests (Rust and web). |
| nit | Wake loop took a write lock every minute | Reads first; writes only when something is due. |
| nit | No upper bound on the snooze time | One year (`MAX_SNOOZE_MS`, `Refused::TooFar`). Test. |
| nit | Date picker snoozed past a deadline without confirming | Goes through the same confirmation as a listed time. |
| nit | Web "tomorrow" wording near midnight on a clock-change day | Tomorrow counted as the next calendar day, not +24 h. |
| nit | `held_file.rs`, `codex_credit_hold.rs` resolve without clearing the snooze columns | Not changed: every reader of a snooze requires `status='open'`, so a resolved card is never listed, woken or rung. |

Open questions from the review:
- Relay approval/question copies while snoozed: deferred with the approval/question Telegram item.
- Medium-width window with an empty list shows Snoozed only once the side list is opened: kept (the rail is the list there).
