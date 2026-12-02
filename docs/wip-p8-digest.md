# P8 Digest & Chat Lifecycle — Hold Fix Status (`p8-digest`)

- **Branch / Worktree:** `p8-digest` in `~/Projects/ppm-rs-p8-digest` (based on `main@de39cdab`, previous submission `f869b2f4`).
- **Status:** All 3 Reviewer B hold points fixed, verified, and ready for re-review. No further cargo/suite runs tonight (quota pause before 01:15 +07).
- **Binary:** `~/.cache/ppm-rs-p8-digest-bin/ppm-server` (`sha256=48931daf5dd01d2a76434ef8c9813d9cec9a1fac8072bace9a1adec509d5d8f8`).

## Reviewer B Hold Points — Resolution

1. **Digest delivery acknowledgement & `on_bound` vs `pending.insert` race**
   - `ppm-server/src/assistant/startup.rs`: `deliver_ask` now calls `register_pending(&client_message_id)` *before* `chat.submit(...)` and always returns `started: false` instead of inferring start from `Handle::submit`. `taken` is persisted only on real `turn_started` carrying that `clientMessageId`.
   - `ppm-server/src/assistant/digest.rs`: added `state_lock: Mutex<()>` (lock order `state_lock` → `st`, never across `.await`) and `St::acknowledged: HashSet<String>` to coordinate both orderings atomically:
     - Fast start (`on_bound` before `deliver_ask` persists `delivered`): `on_bound` records the id in `acknowledged`, and `ask` writes `delivered` + `taken=true` atomically.
     - Queued/slow start (`deliver_ask` persists `delivered` with `taken` unset, then `on_bound` fires later): `on_bound` flips `taken=true` on disk; restart before `on_bound` leaves `taken` unset so `resume()` redelivers once.
     - Submit error path clears all pre-registered ids from `pending` and `acknowledged`.
   - Added 3 deterministic unit tests in `digest::digest_trace`:
     - `on_bound_before_deliver_ask_persists_still_marks_taken_and_blocks_restart_redelivery`
     - `restart_before_on_bound_redelivers_once_and_late_on_bound_marks_taken`
     - `deliver_ask_error_cleans_up_pre_registered_pending_and_acknowledged`
   - `tests/contracts/p8-digest.mjs` + `tests/contracts/digest-fixture-claude.py` + `tests/contracts/run-p1.sh`: replaced manual `taken` edits with 3 real boots (Boot 0 → Boot 1 → Boot 2):
     - Boot 0 arms the real next UTC minute boundary while `beta` & `delta` are held: verifies only idle `alpha` is marked `taken=true`, then releases `delta` and verifies `taken[delta]=true` via live `on_turn_bound` while `beta` stays un-taken.
     - Boot 1 (SIGTERM restart with zero edits to `taken`) verifies only un-taken `beta` is redelivered once (`redelivered[beta]=true`, fresh `clientMessageId`, `taken[beta]=true`) while `alpha` & `delta` are not redelivered (`alphaAskCount=1`, `deltaAskCount=1`, `betaAskCount=1`, `gammaAskCount=0`).

2. **`TurnOrigin::claim_on_arrive` session-origin priority `next` & subsequent queued owner**
   - `ppm-server/src/assistant/full_mode.rs`: aligned `TurnOrigin::claim_on_arrive` with TS `src/server/ws/chat-turn-origin.ts:49` (`!m.scripted && m.priority !== "later" && m.origin !== "extension"`): non-scripted `Session` `priority: "next"` joining a running `Ws`/`Telegram` turn now takes active ownership (`Session`), dropping the turn out of Full mode's user-started scope.
   - `ppm-server/src/chat/socket.rs`: added `compute_next_origin` / `enqueue_prioritized` and `Turn::sync_next_origin` in `enqueue` and `take_queued`, plus updated Codex `turn/steer` active origin so a steered `Session` `next` never leaves a stale `next_origin` behind for subsequent queued turns.
   - Extended `full_mode::tests::turn_origin_transitions_respect_later_and_user_takeover` and added `chat::socket::session_next_steer_updates_active_owner_and_preserves_subsequent_queued_owner`.

3. **Boot 2 final digest card `wake` delivery (`pending` → `delivered`) & `check` diff output**
   - Root cause: Rust `startup.rs` had registered only `restart_news::create_source` on `WakeQueue`, never a card wake source, so `assistant_cards.wake` remained `'pending'` forever.
   - `ppm-server/src/assistant/startup.rs`: implemented and registered `CardWakeSource` (`"cards"`, matching TS `src/services/assistant-wake/manager-wake-sources.ts::createCardWakeSource`), called `queue.tick()` after `queue.start(...)`, and wired `digest_deps.create_card` to call `wake_queue.schedule(&main)` when a card with `wake=true` is created. Added unit test `card_wake_news_formats_digest_notice_matching_ts_shape`.
   - `tests/contracts/basic-lib.mjs`: fixed `check(label, cond, detail, rsDetail)` to print both `ts` and `rs` values (plus first diff) instead of comparing `detail` to itself.
   - `tests/contracts/p8-digest.mjs`: Boot 2 now polls with a 15s bound until BOTH TS and Rust reach `assistant_cards.wake === "delivered"` (without normalizing `wake` away) and passes `cards.ts, cards.rs` to `check`.

## Verification Results

- `cargo test --locked -j 6 -p ppm-server` (`CARGO_PROFILE_DEV_CODEGEN_UNITS=32`): **806 passed, 0 failed** (including all 5 new unit tests).
- Paired suites on private ports **8413 (Rust) / 8415 (TS)**:
  - `p8-digest` Run 1: **103/103 pass, 0 fail** (Boot 0: 81/81, Boot 1: 15/15, Boot 2: 7/7)
  - `p8-digest` Run 2: **103/103 pass, 0 fail** (Boot 0: 81/81, Boot 1: 15/15, Boot 2: 7/7)
  - `p8-digest` Run 3: **103/103 pass, 0 fail** (Boot 0: 81/81, Boot 1: 15/15, Boot 2: 7/7)
  - `p8-startup`: **23/23 pass, 0 fail** (Boot 0: 5/5, Boot 1: 12/12, Boot 2: 6/6)
  - `p5-approval`: **19/19 pass, 0 fail**
  - `p6-controls`: **19/19 pass, 0 fail**

## Next Steps (Tomorrow — Do Not Start Until Manager Resumes)

- Wait for Reviewer B re-review / integration of `p8-digest` (`report_to_assistant` remains untouched for `p8-cards`; `assistant::startup::answer_digest` hook preserved).
- Resume `p8-assistant-mcp` in clean worktree `~/Projects/ppm-rs-p8-amcp` (branch `p8-assistant-mcp` at `de39cdab`, ports 8443 TS / 8445 Rust) once Manager directs.
