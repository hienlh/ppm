# AI-to-AI messages (ppm/373)

Manager chats can message the PPM Assistant and other projects' manager chats, and a blocked card can name who should unblock it.

## Doors
| Door | Who | Where | Delivery |
|------|-----|-------|----------|
| `message_assistant { text, about?, urgent? }` | a project's manager chat | `ai_messages/message_assistant.rs` | queued in `ai_messages`, then the Assistant's main session gets a turn through the wake queue (source `ai-messages`, `ai_messages/wake_source.rs`) |
| `message_manager { project, text, about? }` | a project's manager chat | `collab/message_manager.rs` | straight into that project's **manager chat**, which the server picks; never any other chat |
| `needs { from, ask }` on `report_to_assistant` (needs_decision, urgent, failed) and on `report_reply` (outcome blocked) | a project's manager chat | `ai_messages/blocked.rs` | the user still gets the card. `from: "assistant"` → the Assistant. `from: "<project>"` → that project's manager, or through the Assistant when the level is `assistant`. When that manager runs with more permissions than the caller nothing is handed, neither directly nor through the Assistant: the user decides on the card, and `handedTo` says why. A hand-off never waits on a card. An urgent card's ask passes quiet hours. Recorded as `payload.handedTo`. PPM never guesses the target from the text. |
| `ai_messages_read` | the Assistant | `ai_messages/read_tool.rs` | read-only history; marks the turn's provenance as read |

A blocker PPM files for a manager's `report_reply outcome=blocked` (`card_owed_answer.rs`) now wakes the Assistant (`wake='pending'`, `payload.blocked`) while the level is not `off`, whether or not `needs` was given (with `needs` the Assistant gets two notices about one blocker, in the same turn as a rule).

## Invariants
- An AI message is never the user's words: no `<ppm-user-words-v1>`, no card answer, no card-answer credit, no lifting of the Assistant's send pause. The Assistant's turn is PPM-started (origin `watch`, provenance `started_by=ppm`, reason `news`), so it may only message manager chats in it.
- The receiving manager runs the message in its own permission mode under its own project's rules. A target with more permissions than the sender asks the user first (`escalation` card, as for `send_to_session`), and only after every check below has passed; there is no "allow for this session" for AI messages.
- Every AI text, title and project name passes `neutralize_ppm_tags` before it is stored. Only the server writes `<ppm-ai-messages-v1>` (the Assistant opener, `ai_messages/block.rs`) and the from-session block with `kind: "manager"` (its header line is pinned in Rust and in `src/shared/chat-from-session.ts`).
- Checks (`ai_messages/guard.rs`): the level, a secret-shaped value (refused, and the stored text is withheld), the same text to the same place within an hour (duplicate, sent once), at most `ai_messaging_per_hour` per sender (default 8), and the pair loop guard.
- Loop guard (`ai_messages/pairs.rs`, reworked in ppm/504): counts **answers back and forth**, not traffic. A message adds one only when the other chat sent the pair's last message, within 30 minutes, about the same thing (`about.task`, else `about.card`; a side naming nothing matches anything). A message in the same direction as the last one (a report) leaves the count; another task or a longer gap starts it from 0. `via` `route_failed`, `auto` and `blocked_card` (PPM's own passes) never count. The pair (manager↔manager, or manager↔Assistant, the Assistant's own `send_to_session` to a manager counted too) is paused at `ai_pair_cap` answers (`ai_pair_cap_assistant` with the Assistant) and gets one `budget` card with `payload.aiPair`.
- While paused, a refused message is kept on the card (`payload.aiPair.held`, at most 10, 300 characters each, `heldMore` beyond) and shown in PPM and on Telegram. The pause ends when the user writes in either chat (hook in `chat/socket.rs` `publish_user_message`), presses **Let them keep talking** on the card (`POST /api/assistant/cards/:id/resume-pair`, Telegram op `resume_pair`), or by itself after `ai_pair_reopen_minutes` (a sweep each minute, `pairs::start`). However it ends, each chat whose message was held gets a PPM note naming what to send again (the Assistant's goes to its current main session). The sender's hourly cap stays the ceiling a real loop hits whatever reopens it.
- Routing marks (`collab/turn_routing.rs`, `collab/route.rs`, ppm/507): a manager's message gives the receiving turn an origin only when it names a task of the sender's project (`about.task`) or a `forProject`. A report the turn sends up follows the origin; what it hands down with `send_to_session` carries the project only when named (`for_project`, `about.task`). The safety net that passes a manager's last words on ignores the projects a message came straight from (naming them is answering), so a status line wakes nobody.

## Settings (Assistant settings row)
- `ai_messaging_level`: `off` | `assistant` (managers → Assistant; **default**) | `managers` (also manager ↔ manager). An AI raising it asks a card; lowering does not.
- `ai_messaging_per_hour`: 1–30, default 8. Raising asks a card.
- `ai_pair_cap` (default 8) and `ai_pair_cap_assistant` (default 16): 4–40 answers. Raising asks a card; lowering does not.
- `ai_pair_reopen_minutes`: 0–1440, default 60; 0 = only the user reopens. Shorter, or from 0 to a time, asks a card; longer or 0 does not.
- `PUT /api/assistant/settings {"ai_messaging_level":"managers"}` changes only that key: since ppm/398 a body that leaves out the instructions, providers or MCP servers keeps the saved ones.

## Tests
Rust unit tests sit in each module (`ai_messages/pairs_tests.rs` for the loop guard, `collab/cross_project_routing_tests.rs` for routing marks). `tests/web/ai-message-tool-cards.test.tsx`, `ai-messages-line.test.tsx`, `ai-pair-pause-card.test.tsx`, `from-session-manager-kind.test.ts`. End to end: `tests/e2e/ai-messaging-e2e.mjs` (fake Claude CLI making real MCP calls; desktop and a 390px phone).
