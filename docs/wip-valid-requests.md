# WIP Handoff: `p8-valid-requests` (Valid-Request Audit & Approval Claim State Machine)

- **Branch / Worktree:** `p8-valid-requests` at `/home/thawngho/Projects/ppm-rs-p8-valid`
- **Base integrated:** `main@eee472ab` (`git merge-base --is-ancestor main HEAD` passes)
- **Last reviewed code commit:** `cc374665` (binary `/home/thawngho/.cache/ppm-rs-p8-valid-bin/ppm-server`, SHA-256 `5592e1d069df90e20f159800857080d8c790617d8962ae3edb29239a3be11f0c`, target `~/.cache/ppm-rs-p8-valid-target`)
- **Test baseline at `cc374665`:** 926/926 `cargo test -p ppm-server` unit tests green; 10/10 paired suites green (`p8-valid-requests` 99/99, `p8-route-coverage` 193 HTTP pairs / 0 501s / 0 diffs, `p8-remembered-approvals`, `p8-assistant`, `p8-telegram`, `p8-schedules`, `p8-digest`, `p5-approval`, `p10-antigravity-chat`, `basic-sessions`).
  - *Note on `p6-controls`:* pre-existing regression from `main@73c79fa3` (`LateReplySource` wakes Codex Assistant with `NEWS_OPENER` into `tests/e2e/fixtures/replay-codex.py:546` `else: "open turn"` with no `done()`). Untouched on this branch.

---

## 1. 4-State Approval Claim Machine

Implemented in `ppm-server/src/chat/approval_queue.rs` and driven by `ppm-server/src/chat/socket.rs`.

### States (per provider approval `request_id`)

| State | In `Cards` (`pendingApproval` / `provider` queue)? | `Cards.claims[id]` | Meaning |
|---|---|---|---|
| **`Absent`** | No (or `ppm:*` / `origin == "endpoint"`) | `None` | Definitively gone or non-provider card (`ClaimOutcome::Missing`). |
| **`Open`** | Yes | `None` | Waiting for a decision; claimable by the next caller. |
| **`Queued(token)`** | Yes | `Some(ClaimPhase::Queued(token))` | Exclusively claimed by one caller (monotonic `NEXT_CLAIM_TOKEN`), enqueued toward the actor, not yet dispatched to the provider. |
| **`Dispatching(token)`** | Yes | `Some(ClaimPhase::Dispatching(token))` | Actor verified `token` and is actively writing the decision to the provider (or answering a held card). |

### Transitions & Transition Ownership

| Transition | Trigger / Method | Exclusive Owner | Notes |
|---|---|---|---|
| `Absent -> Open` | `Cards::offer` | Actor / server | Shows card (or queues behind another provider card). |
| `Open -> Queued(token)` | `Cards::claim(&state, id)` -> `ClaimOutcome::Claimed { card, token }` | Caller (`answer_provider_card` HTTP/Telegram, `dispatch_ws_provider_approval` WS, `Turn::approval` extension timeout) | Concurrent `claim` during `Queued(_)` or `Dispatching(_)` returns `ClaimOutcome::Busy` (never `Missing`). `claim` in `Absent` returns `ClaimOutcome::Missing`. |
| `Queued(token) -> Open` | `Cards::cancel_queued(id, token) -> bool` (via RAII `ClaimGuard::drop`) | **Caller only** (holding matching `token`) | Runs on `commands.send` failure/timeout, `ack_timeout`, or caller future drop/abort. Returns `false` and does nothing if state is already `Dispatching(token)` or another token. |
| `Queued(token) -> Dispatching(token)` | `Cards::begin_dispatch(id, token) -> bool` | **Actor only** (all 4 `approval_response` handlers: Claude `socket.rs:2510`, Codex `socket.rs:3598`, Antigravity `dispatch_acp_permission_response` `socket.rs:1680`, Idle `run` `socket.rs:3108`) | If `false` (cancelled pre-dispatch / mismatched token / gone), actor performs **0 provider writes** and sends `ApprovalAck::Failed`. |
| `Dispatching(token) -> Open` | `Cards::release_dispatch(id, token) -> bool` | **Actor only** | Runs when provider write (`conn.send`, `rpc.send`, `AcpRpc::respond`) returns `Err`. Restores `pending`/`pending_perms` entry and sends `ApprovalAck::Failed`, leaving the DB card `open` for retry. |
| `Dispatching(token) -> Absent` | `Turn::finish_answered_provider_card` -> `Cards::finish` | **Actor only** | Runs after provider write succeeds (`Ok(())`), or via `Cards::finish(..., "request_ended")` + `ApprovalAck::Stale` if the provider map no longer has the request. Since the Hold 6 fix the actor first records a remembered approval and writes the mirrored DB card's durable answer (`persist_answered_card`), then clears the claim, then acks. |
| `Open \| Queued(_) \| Dispatching(_) -> Absent` | `Cards::clear_all` | Actor / `Chats::delete_session` | Runs on turn end (`turn_ended`), cancel, or `DELETE /chat/sessions/:id` (with out-of-band `deleted: watch::Sender<bool>` and `acks.drain()` -> `ApprovalAck::Failed`). |

### Lock-Order Invariant (`socket.rs:132`)

Always acquire locks outermost-first: `Chats` map -> `Handle.state` -> (`Handle.preview` **OR** `Handle.cards`, never both together). Never acquire `cards` before `state` or hold `cards` while taking `preview`.

---

## 2. All 6 Reviewer A Holds & Resolutions

1. **Hold 1 (on `daa02906`) — Split-brain WS vs HTTP & missing TS guards:**
   - *Issue:* WS and HTTP could both dispatch conflicting decisions for the same live approval; `assistant/chat_control.rs` lacked TS guards (`ppm_ui`, vault, `db_execute`, incomplete `deciding_input`, `collab_approvals`, `assistant_approvals`).
   - *Fix (`55c0be80`):* Unified atomic claim across WS/HTTP/Telegram/extension timeout, added TS guards in `assistant/chat_control.rs`, added paired race tests `(f)`–`(h)` in `tests/contracts/p8-valid-requests.mjs`.
2. **Hold 2 (on `55c0be80`) — Premature WS DB resolution & unscoped `requestId` lookup:**
   - *Issue:* WS resolved/announced the DB card before `commands.send(v).await` (actor exit on full mailbox left DB resolved with no provider write), and `resolve_open_request_card_in_db` matched by `requestId` alone without session scoping.
   - *Fix (`7ccb8926`):* Moved WS DB resolution inside the actor loop after provider dispatch; scoped `resolve_open_request_card_in_db` by owning session + `codex_sessions` aliases (`docs/deviations.md`); pinned colliding `requestId` across two sessions in `p8-valid-requests.mjs` `(i)` and unit test in `socket.rs`.
3. **Hold 3 (on `7ccb8926`) — Ignored Antigravity ACP write errors & saturated-mailbox session delete:**
   - *Issue:* `acp.rs:167` `AcpRpc::respond` returned `()` and swallowed `write_line` errors; `Chats::delete_session` ignored `try_send(cancel)` errors so a queued `"allow"` could still hit a live actor after deletion.
   - *Fix (`357d62fc`):* `AcpRpc::respond -> Result<(), String>` + `dispatch_acp_permission_response`; out-of-band `deleted: watch::Sender<bool>` checked in `CommandInbox::recv` and every actor loop + bounded wait on `commands.closed()`; unit tests for ACP write failure and saturated-mailbox deletion.
4. **Hold 4 (on `357d62fc`) — HTTP/Telegram returning `"answered"` on `try_send` before actor write:**
   - *Issue:* `Chats::answer_approval` returned `"answered"` on `try_send`, letting `card_actions.rs:355` write DB `"answered"` and return HTTP 200 before the actor wrote to the provider (and Telegram called the same method).
   - *Fix (`2e956510`, `9ec7fcd4`):* Carried oneshot `ApprovalAck` (`Answered` / `Stale` / `Failed`) through `Chats::answer_approval`, HTTP `card_actions.rs`, and Telegram `approval_cards.rs`; separated `"failed"` (HTTP `502`, DB card stays `open`, 0 events; Telegram keeps card/buttons open) from definitive `"stale"` (DB card -> `resolved` `"No longer waiting"`, HTTP `200 stale:true`); pinned end-to-end HTTP + Telegram tests.
5. **Hold 5 (on `9ec7fcd4`) — In-flight claim mapped to definitive stale & claim released on 10 s ack timeout:**
   - *Issue:* `socket.rs:427-430` returned `"stale"` when another claim was in flight (letting a concurrent HTTP loser close the open DB card as `"No longer waiting"` before the winner's write failed); `socket.rs:467-487` released the claim on ack timeout even though the queued command could still execute late.
   - *Fix (`e3f34aff`, `a8882942`, `cc374665`) — **accepted by A**:* Replaced `HashSet` with 4-state `ClaimPhase::{Queued(token), Dispatching(token)}` and `ClaimOutcome::{Claimed, Busy, Missing}`; HTTP `"busy"` -> `409 approval_in_progress` (DB stays `open`, 0 events) and Telegram `AnswerOutcome::Busy`; RAII `ClaimGuard` cancels only `Queued(token)` on timeout/abort (`begin_dispatch` rejects cancelled tokens with 0 writes) and preserves `Dispatching(token)` with the actor; pinned `claim_state_machine_enforces_ownership_busy_cancel_and_dispatch`, `answer_card_distinguishes_busy_and_failed_from_definitive_stale`, `http_card_answer_delayed_actor_timeout_cancel_and_retry_never_double_dispatches`, and `http_card_answer_concurrent_loser_and_failed_winner_keep_db_card_open`.
6. **Hold 6 (on `cc374665`) — fixed, awaiting A (see Section 3).**

---

## 3. Hold 6 (`cc374665`)

### Resolution
- **One owner:** `Turn::finish_answered_provider_card` runs, after the provider took the answer: `persist_answered_card` (an `assistant_card` answer → `answer_open_request_card`, any other → `resolve_open_request_card`), then `finish_provider_card` (card + `Dispatching` claim cleared), then `send_ack(Answered)`. The three actor sites record the remembered approval before calling it, so a 200 never precedes the rule.
- **Caller side:** `answer_provider_card` returns only the outcome; `answer_approval` no longer records anything; `ClaimGuard` lost `orphan_http` and does nothing once it sees `Answered`.
- **Normal 200 kept:** `card_actions::answer_card` on `"answered"` still CAS-es `open → answered` (non-actor callers need it); when that fails because the card is already `answered` with this caller's decision, it returns `Ok(Changed)`. A card answered with another decision stays `409 already_answered`.
- **Loser between the write and the release:** the claim still stands after the actor has written the card, so a concurrent loser can get `busy` with a card that is no longer open; `card_actions` then answers `409 already_answered` (never `approval_in_progress` beside an answered card). Caught by `p8-valid-requests` case 713 (WS wins the race), pinned in `answer_card_reports_the_actor_written_answer_as_its_own_success`.
- **Tests:** `http_card_answer_durable_success_is_owned_by_the_actor_after_provider_success` (barriers after provider success and after the durable write: (a) second caller → 409 `approval_in_progress`, then 409 `already_answered`, first caller 200; (b) first caller dropped → claim stays with the actor, card answered, retry 409; (b2) dropped right after the ack), `answer_card_reports_the_actor_written_answer_as_its_own_success`, the (a2) actor mirror reordered.

### Hold 7 (`487be409`): a card write the database refuses
- **Raised:** `persist_answered_card` returned `()` and both `card_store` helpers dropped `api::db` errors, so a refused write still cleared the claim and acked `Answered`; with the caller gone the card stayed open, or a retry marked it stale although the provider had decided. TS (`answerCard`) has the same gap: the provider is answered, the transition throws (500), a retry resolves the card "No longer waiting". Rust diverges (row in `docs/deviations.md`).
- **Fix:** `answer_open_request_card` / `resolve_open_request_card` return `Result<bool, String>` (`Ok(false)` = no open mirror, `Err` = the database refused). `settle_provider_answer` (what `Turn::finish_answered_provider_card` runs) on `Err` keeps the decision in `Cards::persists` (`hold_persist`) before the live card and its claim go, then `spawn_persist_retry` retries the write (50 ms doubling to 5 s, up to an hour) and acks whoever still waits. While a write is pending, `claim` is `Busy`; `answer_provider_card` first takes the pending write (`take_persist`) and retries it alone, `busy` if it fails; an ack timeout with a write pending is `busy`, not `failed`.
- **Test:** `http_card_answer_survives_a_refused_card_write_after_provider_success` with a per-request fault switch (`card_store::tests::fail_request_card_writes`): (a) the caller waits, one refused write, 200 answered; (b) the caller is gone and the database keeps refusing: the decision is kept, a retry is 409 `approval_in_progress` with the card open, and after recovery the card is answered with the provider's decision; one provider write in each.

### Hold 8 (`b21fc3a8`): nothing a caller holds can outlive it

- A pending card write has one owner, the task `settle_provider_answer` spawns (`write_answered_card`). It is registered (`Cards::hold_persist`) before the first try, so every claim on the request is busy from then on. The task writes until the card is stored, with backoff from 50 ms to 5 s, and gives up after an hour. It acks whoever still waits. The actor awaits only how the first try went, so dropping the actor's future does not stop the write.
- An HTTP retry that finds a write pending takes no lease. It nudges the writer (`Notify`) and watches a `watch` channel for up to 2 s (`PERSIST_NUDGE_WAIT`), then answers `answered` or `busy`. If it is dropped, it leaves nothing behind.
- The audit found manual `release_dispatch` after an await at three dispatch sites: Claude, Codex and ACP. The held-card path had no release at all. Each of the four now holds a `DispatchGuard`, which gives the request back (`Dispatching(token) -> Open`, checked against the token) when it is dropped. The caller-side claims were already RAII (`ClaimGuard`).
- Test (c) in `http_card_answer_survives_a_refused_card_write_after_provider_success`: a retry is dropped while it waits on a write it nudged and that write was refused. After the database recovers, the card has the original decision, the pending record is gone, a later answer gets `already_answered`, and the provider was written once.

### Hold 9 (`f3bf6578`): nothing awaits between the provider's success and the hand-off

- Rule: the statement after a successful provider write hands everything to the writer task, with no await in between. That covers the decision, the answer to remember, the card write and the ack. `Turn::hand_off_answer` is synchronous and calls `accept_provider_answer`, which registers the write (`hold_persist`) and spawns `write_answered_card`. The actor keeps an `AcceptedAnswer` whose `settle` only finishes the live card. Dropping it at any point loses nothing.
- The writer remembers the answer first (`RememberAnswer`, `remembered_approvals::record_answer`), then writes the card, and only then acks. It owns the ack. It waits for the actor's `finished` signal (or its drop), so the live card still goes before the caller hears. Before this change the first try handed the ack to the actor, so an actor dropped after the first try was in, but before it read the result, dropped the ack.
- Each provider arm marks its success point with `// PROVIDER-ACCEPTED:`. `nothing_awaits_between_a_provider_success_and_its_hand_off` reads `socket.rs` and fails if any `.await` appears between a marker and `self.hand_off_answer(`.
- `a_decision_the_provider_took_survives_the_actor_dropped_at_every_await` replays the arm from the provider write on. It drops the actor after 0, 1 or 2 polls. The writer is held at a test barrier (`gate_writer`) before remembering, before its first write, or before a retry, with the database refusing the first write or not: 18 cases. In every case:
  - the rule exists;
  - the card is answered with the provider's decision;
  - the claim and the pending write are gone;
  - the caller hears `Answered`, and the rule already exists at that moment.

Await audit, from each provider write to the hand-off:

| Path | Provider write | Awaits after success, before the hand-off | Now |
|---|---|---|---|
| Claude (`control_response`) | `conn.send(…).await` | `remembered_approvals::record_answer(…).await` (`api::db`) | moved into the writer; the remaining steps are sync (the `allow_for_chat`/`allow_for_project` rule, the `emit`, the `trace`) |
| Codex (`approval_response`) | `rpc.send(…).await` | `record_answer(…).await` | moved into the writer; the remaining step (the `trace`) is sync |
| ACP / agy (`approval_response`) | `rpc.respond(…).await` inside `dispatch_acp_permission_response`, which returns `Sent` with no further await | `record_answer(…).await` | moved into the writer |
| Held card (Claude and agy loops) | none (the CLI that asked is gone) | none: `answer_held_card` removes the id and hands off synchronously | unchanged |
| After the hand-off, in the actor | – | `AcceptedAnswer::settle` → `first.await` | cancel-safe: the writer owns remember, the write and the ack |
| `collab/approvals.rs` `answer` (session-collab card, not a provider) | `removed.answer.send(…)` (sync) | `record_answer(…).await` in the HTTP handler | spawned, and the reply awaits the task's handle, so a dropped caller no longer loses the rule |

### Hold 10 (`229b3624`): the writer owns the whole settle

- Rule: once the provider takes a decision, one spawned task, `write_answered_card`, owns everything that follows. It remembers the answer, writes the mirrored card, ends the live card and acks. The live card's end is `LiveCard::finish`: it removes the card from the queue, drops the claim, publishes `approval_resolved` and shows and notifies the next card. That end is handed to the writer as an owned closure (`FinishLiveCard`) and runs exactly once, after the first write try, whether the try stored or was refused. The actor's `AcceptedAnswer::settle` only waits for that signal, so it does nothing a drop could skip. `Turn::finish_provider_card` uses the same `LiveCard`.
- Before this change, `settle` was the only caller of `finish_provider_card`. An actor dropped at `first.await` left the card in `pendingApproval` (or the queue), with nothing published. The `DispatchGuard` then reopened the claim.
- A decision's pending write carries the decision it stores (`decision_key`: approved, remember, answers, answersById, built from the `approval_response` command). A caller that finds the write pending (`answer_provider_card`'s persist path) answers:
  - `busy` while the write is not stored;
  - `answered` once it is stored, if it is the caller's own decision;
  - `answered_elsewhere` once it is stored, if it is another decision.
- How callers handle `answered_elsewhere`:
  - Assistant card: 409 `already_answered` with the stored card;
  - Telegram: treats it like stale and closes the card with "No longer waiting.", as the reference does for a request no longer waiting;
  - `chat_answer_approval`: not answered.
- Telegram's `answer()` runs its whole body, from setting `answering` to clearing it, in a task of its own and only awaits that task's handle. A press or typed answer dropped mid-way no longer leaves the card busy for good.
- `answer_provider_card` stays in the caller's task. Its claim is held by `ClaimGuard`, which cancels a `Queued` claim on drop and leaves a `Dispatching` one to the actor, so dropping the call leaves nothing behind.

Tests that pin it:

- `a_decision_the_provider_took_survives_the_actor_dropped_at_every_await`: 18 cases. The test now ends the card with the turn's own `LiveCard`, and a second card waits behind the decided one. After every drop, besides the Hold 9 checks:
  - `claim` reports the request `Missing`;
  - the queued card is in `pendingApproval`;
  - `approval_resolved` for the request went out exactly once.
- `a_retry_hears_answered_only_for_the_decision_the_provider_took` checks:
  - Allow is stored, a retry with Deny gets `answered_elsewhere`, and the same Allow gets `answered`;
  - Allow together with remember gets `answered_elsewhere`;
  - a question answered differently gets `answered_elsewhere`;
  - before the write is stored, every retry gets `busy`.
- `a_press_dropped_mid_answer_leaves_the_card_answerable` (Telegram): a press is dropped while the chat is still answering. The card stays busy until that answer returns, and then a new press reaches the chat and is allowed.

Merge with main `ae0b851b` (session deletion):
- A handle now carries both deletion marks:
  - main's `deleted` flag and `DeleteScope`, which turn admission and the epoch revocation read;
  - this branch's `deleted_signal`, which wakes `CommandInbox` and fails queued approval acks.
- `Handle::mark_deleted` sets both. Main's Assistant delete and this branch's `delete_session` both call it.
- A user message reaching an idle actor after deletion is handed back by the inbox and refused with main's "Session was deleted" (`Turn::refuse_deleted_message`) instead of being dropped silently. `assistant_delete_invalidates_attached_handle_permanently_past_many_other_deletes` pins that behaviour.

### The hold as raised

**Reviewer A's exact hold:**
> On a successful HTTP answer, `socket.rs:1927` clears the card/claim before the actor sends `Answered`, while `card_actions.rs:356` writes the DB later. A second HTTP caller in that window can see `Missing`, mark the DB card resolved/stale, and make the successful first caller return 409. Cancellation after `guard.disarm()` but before `cards.transition` likewise leaves DB completion dependent on the HTTP future. Please give durable success a single owner before removing the claim, preserve the normal HTTP success result, and pin a barrier-controlled test after provider success with a second caller and with the first caller dropped.

### Root Cause & Exact Code Locations
- `ppm-server/src/chat/socket.rs:1890-1940` (`Turn::finish_answered_provider_card`):
  - For `is_http_card` (`by == Some("assistant_card")`), when the HTTP caller is still attached (`!caller_already_gone`), line `1927` calls `self.finish_provider_card(...)` (removing the card & `Dispatching` claim from `Cards`) *before* line `1928` sends `ApprovalAck::Answered` to HTTP.
  - Then `ppm-server/src/chat/socket.rs:516-518` disarms `ClaimGuard` and returns `("answered", ...)`.
  - Only *after* that does `ppm-server/src/assistant/card_actions.rs:356-361` execute `cards.transition(id, "answered", ...)`.
- **Window 1 (concurrent second HTTP caller):** Between `socket.rs:1927` (claim/card cleared) and `card_actions.rs:357` (DB updated), a second `POST /api/assistant/cards/:id/answer` sees `ClaimOutcome::Missing` -> `"stale"` -> `card_actions.rs:380` runs `cards.transition(id, "resolved", "No longer waiting")` -> first caller's `cards.transition(id, "answered", ...)` loses the CAS and returns HTTP `409 already_answered` despite succeeding at the provider.
- **Window 2 (first HTTP future cancelled/dropped):** If the first HTTP caller is dropped after `guard.disarm()` (`socket.rs:517`) and before `card_actions.rs:357`, `ClaimGuard::drop` is a no-op (`disarmed == true`) and the actor already returned `delivered == true`, so nobody persists `open -> answered` and the DB card stays `"open"`.

### Key Constraints for the Single-Owner Fix
1. **Single owner before releasing the claim:** For live provider approvals answered via `assistant_card`, persist the durable DB `open -> answered` transition (and emit the `changed` announcement) **inside the actor (`Turn::finish_answered_provider_card`) *before* calling `self.finish_provider_card(...)` to remove the card/claim**, using the exact `card_id` (or session-scoped `answer_open_request_card`) and returning the persisted card (or carrying an outcome/card through `ApprovalAck` / `Chats::answer_approval`) to `card_actions.rs`.
   - While the DB write runs, the claim stays `Dispatching(token)`, so any second HTTP caller sees `ClaimOutcome::Busy` (`409 approval_in_progress`, DB untouched).
   - Once the DB row is durably `"answered"` and announced, `finish_provider_card` removes the card/claim: any later second HTTP caller hits `open_card` (`card_actions.rs:312`) or CAS conflict and gets `409 already_answered` with the `"answered"` card — never `"resolved"`/`"No longer waiting"`.
   - If the first HTTP caller drops at *any* point (before ack, after ack, after `guard.disarm()`), the DB transition is already owned and completed by the actor; `orphan_http` in `ClaimGuard` is no longer needed.
2. **Preserve normal HTTP success & non-actor callers:**
   - First HTTP caller must still return `Ok(Changed { card, stale: false })` (HTTP `200`, `card.status == "answered"`, `answer: { by: "user", channel: "ppm", at, approved }`).
   - Non-actor callers of `card_actions::answer_card` (in-process `assistant_approvals` / `collab_approvals` brokers in `chat_control.rs` and mock-`Rig` unit tests in `card_actions.rs`) still need `card_actions.rs` to run `cards.transition(id, "answered", ...)` (or read the already-persisted card when the actor persisted it).
   - Remember `card_store::answer_open_request_card` vs exact `card_id`: passing `card_id` through `answer` / command (or checking `cards.get(id)` after actor persistence) guarantees exact-card CAS even if multiple open cards exist.
   - Check `remembered_approvals::record_answer` so it runs once on provider success even if the HTTP caller drops right after actor sends ack.
3. **Required barrier-controlled tests:**
   - Pin a barrier right **after provider write succeeds** (before claim removal / before HTTP completes):
     - **(a) Concurrent second HTTP caller:** second caller arrives at the barrier while first is finishing -> second caller cannot mark the DB card `resolved`/`stale` (gets `409 approval_in_progress` while `Dispatching` or `409 already_answered` after DB commit), first caller returns normal HTTP `200` `answered`, DB card is `answered`.
     - **(b) First HTTP caller dropped after provider success:** drop the first HTTP request future right after provider write succeeds (including after ack delivery / `guard.disarm()`) -> DB card still transitions durably to `answered` (never left `open`), and a later HTTP caller sees `409 already_answered`, not `stale`.
