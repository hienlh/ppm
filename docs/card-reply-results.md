# Results on card replies

A free-form reply to a manager card creates a durable request, keyed by card ID and the forwarded reply ID. Its lifecycle is separate from the original decision. The old approval, draft hash and buttons are never reopened by a result.

## State and delivery

- `pending`: waiting for a result. An explicit promise to check later or ambiguous manager turn stays pending.
- `blocked`: the manager returned a blocker, the turn stopped, or delivery failed. Visible until the user closes it.
- `result`: the result is stored on the same card and marked unread. Reading does not close the request.
- `closed`: the user ended the request. Late results remain stored without reopening it or notifying again.

Waiting on you includes a **Waiting for result** filter and a separate count. It shows the user's request, manager's result and Mark read / Ask again / Close request controls. A new reply is a new request; an older result never closes a newer one.

The existing turn tracker supplies automatic answers when correlation is unambiguous. Multiple pending delivered requests retain the manager text as progress and require an explicit result. A single newly created card is linked automatically for a sole pending request. Short real answers (including “Được anh.”) are valid results; explicit acknowledgements starting with “Ok”, “On it”, “Let me”, “Em đang” or “Đang làm” remain progress, case-insensitively. An OK greeting alone or followed by a work promise stays pending; completed answers after OK and invitations such as Let me know remain results. Let me work promises use the six-word limit unless followed by another explicit work starter. A restart does not replay the user's instruction. Pending IDs and bounded JSON-quoted reply excerpts are included in the current manager's context, and a manager can return a result later with `report_reply`.

## Tools and protection

| Tool/action | Protection | Behavior |
|---|---|---|
| Manager `report_reply(card, reply_id, body, outcome, result_card?)` | Direct, current manager of the card's project only | Stores progress, result or blocked output against the exact reply. Optional result card must belong to the same manager's project. Identical retries are idempotent. |
| Assistant `card_replies_list(card)` | Direct | Reads request state, result, unread marker and reminder flags. Text is untrusted data; title-only Telegram privacy is preserved. |
| Assistant `card_reply_control(..., action: read)` | Direct | Marks the result read. |
| Assistant `card_reply_control(..., action: close/retry)` | Card, including Full mode | Closes the request or starts a new bounded status-reminder budget. |
| Reopen an approval, replay the original instruction, approve a linked result card | Never through these tools | Requires the existing independent user decision flow. |

`report_reply` uses a readable PPM tool card in running, done and failed states. Body limit is 12,000 UTF-16 units; vault values are scrubbed before storage. Automatically captured text retains the tracker's existing bounded buffer and identifies truncated excerpts.

## Bounded reminders

After ten minutes without a result, PPM claims one manager reminder, coalesced by current manager. A running manager or one waiting on a card is not interrupted. At thirty minutes PPM claims one user notification and stops automatic reminders. A manager that never answers leaves a visible request, not an endless wake loop. An explicit blocker or failed delivery stops reminders too. If the manager remains busy until thirty minutes, PPM skips its wake and escalates once to the user instead.

Ask again refuses completed results and requests status; it never forwards the original user instruction a second time. Repeated calls while the retry is already pending do not create new budgets. Claims survive restart. A crash after claiming a manager wake may lose that wake; the durable request and thirty-minute user escalation remain.

## Telegram outbox

Result and escalation events are persisted before notification. Events expire after a hard 24-hour age limit (including quiet hours or a disabled bridge); the card result itself never expires with the notification. PPM-origin stops stay on the card, while Telegram-origin stops receive one notice. Each event/destination has a durable claim. Existing Telegram access, title-only detail, quiet-hours and presence/sound rules still apply. PPM-origin results wait through quiet hours; Telegram-origin replies retain the existing thirty-minute loud window and later silence rules. Replies link back to the same card's Waiting view.

An uncertain Telegram send is not automatically retried: the Bot API cannot provide transactional exactly-once delivery. A crash between claim and acknowledgement may leave Telegram delivery uncertain; the result remains available on the card. The design favors no duplicate sends over blindly replaying uncertain delivery. Known transient failures still use the existing bounded send queue. Neither delivery nor reading grants approval.

A result event linking a card created at or after the reply is the whole answer: the durable outbox restores its ID and title instead of sending an extra result under the old card. PPM-origin replies send no extra message; Telegram-origin replies send only the existing pointer when the new card was not delivered under that user's reply. Older reference cards do not replace the reply body, and a progress link never hides an overdue notice.

## Persistence

Schema version 8 adds `assistant_card_replies`, `assistant_reply_outbox` and `assistant_reply_deliveries`. The capped legacy follow-up JSON remains compatible but is no longer the work queue. Unanswered legacy rounds are migrated as closed history with reminders already exhausted; they neither fill Waiting nor retain old cards. Unclosed requests protect their original card from retention pruning.

Implementation: `assistant/card_reply_requests.rs`, `card_reply_service.rs`, `card_reply_reminders.rs`, `card_reply_outbox.rs`, `report_reply.rs`, `card_reply_tools.rs`; frontend `cards/card-reply-requests.tsx`.
