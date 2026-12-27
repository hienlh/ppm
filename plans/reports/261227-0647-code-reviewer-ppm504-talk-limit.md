# Code review: ppm504 manager talk limit (2709b4ba0..ea9be62c3)

Read-only review. Nothing was compiled or run.

## TL;DR
- No compile or clippy errors found by reading. Types, borrows, imports, `Op` matches, Send-ness and the rusqlite calls all check out.
- Every changed or new Rust and web test traces green by hand. No other test in the repo depends on the old behaviour.
- The guard logic matches the spec. One real race: a message refused right after a pause can be lost before the card exists. There are three Medium gaps (notes, create_session, safety net), plus small items.

## Compile / clippy (verified)
- `api::db` (`db_call.rs:31`) takes `FnOnce(&mut Connection) -> Result<T, Failure>`. Every new closure fits it. `Failure.1` is `pub(crate)`.
- `chat_provider -> Option<&'static str>`. `deliver_system_note -> Result<bool, Failure>` is already boxed as Send in `schedules/pause_notice.rs:138`, so `LiveActions::resume_pair` BoxFut and `tokio::spawn` in `start` are Send.
- `cas_in(&Transaction)`, `card_store::read(&tx)` through deref, and the partial move `(moved.ok, moved.card)` followed by `moved.waiting_moved` (Copy) are fine.
- `Op` gets `ResumePair` at both exhaustive matches: `card_ok.rs:149` (test) and `card_relay.rs:691`. The trait default `resume_pair` keeps the other `Actions` impls compiling.
- `message_manager.rs`: every `Ok(Err(..))` became a tuple. `route.rs` `Ok(Ok((None, about, false)))` matches the tuple. `about` is still mutated, so `mut` is used.
- `origin_of`: the `task_project` borrow ends before `.then(|| ..task)` moves `task`. NLL accepts this.
- `&String == &str` comparisons go through the blanket `&A: PartialEq<&B>` impl. `json!({CAP_KEY: ..})` is already used in `guard.rs:136`.
- No `let db = db()` twice in one scope. `#[path = "pairs_tests.rs"]` resolves against `ai_messages/`.
- provider_lint: `.unwrap_or("claude")` is explicitly not flagged.
- TS: `Play` is exported, `CardButton` has a `primary` variant, the `isObj` type guard works with `.filter`, and `run` accepts `{card}`.

## Tests traced by hand
- All 12 tests in `pairs_tests.rs` pass. For example, ping_pong of 8 gives n=7. The next answer gives n=8, which pauses. 50 one-way reports give n=0. Report, report, report then two more reports gives 2. Another task gives 0; window + 1 ms gives 0; Some then None gives 1. Assistant pair pauses at i=16. Held: 301 chars, 10 kept, heldMore=3.
- `card_format` pair test, `settings_entries` `ai_pair_limits_ask_only_when_loosened`, the new `origin_of` test and the edited forged-block test all pass.
- `cross_project_routing_tests`: the two rewritten tests pass. The other 9 do not depend on hand-down inheritance: their hand-downs name `about.task`, or the hand-down chat has no origin.
- Grep for the old cap behaviour, old card title/body/refusal text and hand-down `forProject`: only the files already updated.
- e2e PINGPONG: 9 one-way reports leave n=0. The ping-pong then reaches n=8 on message 9 (pause), and message 10 is refused and held. The note line `- "PINGPONG 0 …"` does not re-trigger the fake CLI. The hourly cap of 30 holds (alpha about 23, beta 10).

## Findings

### Medium
1. **A refused message can be lost before the card exists.** `message_manager.rs:274` delivers to the target first. `file_pause_card` (which sets `ai_message_pairs.card_id`) only runs at `:323-325`. If the target answers in that gap, `pairs::hold` (`pairs.rs:177`) finds `card_id` NULL and returns None. The message is dropped. Its sender still gets `PAUSED_REFUSAL` ("PPM shows this message to the user on the pause card … PPM tells you"), so it never resends. The same thing happens when the card is dismissed or failed to file.
   - In production this needs a fast responder. The e2e fake CLI is fast, so the assertion at `ai-messaging-e2e.mjs:147` (`held.some(PINGPONG 0)`) can flake.
   - Fix: create the card id inside the same transaction as the `count` that pauses (in `enqueue`), or keep held rows on the pair row and copy them onto the card when it is filed.
2. **Writing in a chat reopens the pair without telling held senders.** `pair_pause.rs:120` resolves the card but never calls `tell_held`. Yet `PAUSED_REFUSAL` (`pairs.rs:43`) and the module doc (`pairs.rs:11-13`, "Each sender of a held message is then told") promise a note.
   - Scenario: the user writes in chat A. Chat B's held messages sit forever on a resolved card.
   - Fix: run `tell_held(held, by_user=true)` for the cards `user_wrote` resolves, or reword the refusal and the doc.
3. **create_session still hands the origin down.** `collab/create.rs:215` and `:651` still use `route::origin_meta` (`route.rs:180`), so a child created in a turn with an origin gets `forProject` and its reports route away. That is the same leak ppm/507 fixed for `send_to_session` in `plan_send`.
   - Scenario: Pex's manager gets ppm's message about ppm/396 and opens a new chat instead of sending to an existing one. That chat's reports on Pex's own work go to the ppm manager.
   - Either apply the same rule (carry it only when named) or say why it is excluded.
4. **The safety net now ignores the project a request came straight from.** `turn_routing.rs:340-341` drops it from the names in the manager's last words.
   - Scenario: ppm's manager asks nxsys about ppm/396. The nxsys manager ends with "This is PPM's work, not ours" and sends nothing.
   - Before: `pass_on` reached `deliver(Auto)`, `loop_reason` refused the pass back to ppm, and the PPM Assistant was told (the 25/12 "nobody noticed" protection).
   - Now: `found` is empty and nobody hears. The requester waits.
   - The status-line case can be kept quiet while still waking the Assistant when the words say "not ours" (passed_on=false and the turn sent nothing).
5. **Telegram card size is not bounded for held messages.** `card_format.rs:606-618` lists up to 10 entries of 301 characters plus a title, after a body of about 420 characters. That is roughly 3.9-4.5k visible characters, above `TELEGRAM_CARD_ROOM` (3800) and Telegram's 4096 limit with long chat titles. The fallback in `format_manager_card` does not shrink this list, so the send or edit fails. Fix: cut held lines to fit the room (fewer lines, or about 120 characters each on Telegram).
6. **Notes for the Assistant can go to a retired Assistant session.** `send.rs:472` holds `notify = from.original`, the Assistant session at the time of the refusal. Assistant session ids rotate (`pairs.rs` "its session ids change"). `tell_held` calls `deliver_system_note("__assistant__", old_id)` with `OpenPolicy::Any`, which reopens an old Assistant chat and starts a turn there. Fix: when project is `__assistant__`, send to `assistant::sessions::main_id`.

### Low
7. `send.rs:744-751` calls `count` outside a transaction (SELECT, then UPSERT), while `enqueue` counts inside an IMMEDIATE transaction. A concurrent manager-to-Assistant message can make the Assistant side lose one step. The old `consecutive=consecutive+1` was atomic. Fix: wrap it in `transaction_with_behavior(Immediate)`.
8. `hold` runs before the duplicate check (`guard.rs:98` comes before the duplicate check). An LLM retrying the same text fills all 10 slots with copies. Fix: skip a held text identical to one already listed for the same sender.
9. Held rows that skip the surfaces or get wrong notes:
   - `route::to_assistant` (`route.rs:458`, via `route_failed`) and `blocked::hand_needs` hold messages but never `announce_card`, so the surfaces do not refresh.
   - Those senders later get "send it again" for a message PPM itself passed on.
10. Upgrade: rows paused before this change with `closed_at` older than 60 minutes lift at the first sweep after the update. Their cards resolve as "Reopened by itself after the time you set", though the user never set a time. Acceptable, but worth a changelog line.
11. A dismissed pause card stays paused, with no button, until the time passes. With `ai_pair_reopen_minutes=0` it stays paused until the user writes. Its held senders are never told.
12. `pairs.rs` is 258 lines (the user rule is about 200). `outcome-card.tsx` exports a constant from a component file, which may trigger the react-refresh lint.

## Plan follow-ups
- Items 1-5 of the brief are implemented as described. The caveats are 1 (race), 2 (no note on user write) and 3 (create_session).
- Not verified: the live Telegram press path end to end, and the e2e (not run).

## Unresolved questions
- Is losing Assistant visibility in finding 4 intended, or should "not ours" with nothing sent still go to the Assistant?
- Should `create_session` follow the same rule as hand-downs?
