# ppm/475 cross-project routing: code review (5a367397c..1b0c23065)

Read-only review. No cargo/bun/tsc run (the brief said not to). Everything below comes from reading the code: call signatures, borrows, SQL and test assertions were each traced to the code they hit.

## Verdict

- **Compile:** no hard errors found. One dead-code pair breaks `cargo clippy -D warnings` (C1).
- **Tests:** every Rust test (7 integration, plus the unit tests in route.rs, turn_routing.rs and message_manager.rs) and both web test files should pass as written. They rely on the same `insert_test_handle` + `deliver_collab` path the existing message_manager test already uses.
- **Logic:** 3 high, 5 medium, 3 low. The tests cover the happy path well and miss every hole below.

## Compile / lint

- **C1 [compile-warning, fails clippy -D warnings]** `collab/send.rs:230` `envelope` has no caller left. Its two callers (send.rs old :514, create.rs old :214) now use `envelope_with`. `envelope_for` (:234) is then only called by `envelope` and by a test in create.rs:969, so a non-test build warns "functions `envelope` and `envelope_for` are never used". Fix: delete `envelope`, and either put `#[cfg(test)]` on `envelope_for` or point the create.rs test at `envelope_with(.., None)`.
- Checked and fine:
  - Each `api::db` move closure (captures are owned and `Send`; `&mut Connection` coerces to `&Connection`; rusqlite errors become `Failure` through `From`).
  - The partial moves of `Routed` in `route::deliver` (the struct has no `Drop`).
  - The `mut came_from` that gets mutated inside the move closure (the `mut` is needed).
  - Moving `about` inside the `forward` early-return branch of `message_manager::call`.
  - The struct-field coercions from `&String` to `&str` in `pass_on`.
  - The `&Lifecycle` pattern bindings.
  - Visibility: `target_manager` is now pub(crate); `quote` and `envelope_with` are pub(super) and seen by sibling modules.
  - The `plog!`/`log_warn!` argument shapes.
  - `LazyLock` (already used in pair_limit.rs).
  - Clippy: `let mut out = out` does not trip `redundant_locals`, because the mutability changes.

## Logic / security

- **L1 [logic, HIGH] A routed reply never settles `wait: true`.** `route::plan_send` runs at send.rs:323, before `collab_waits.settle` at send.rs:517.
  - How it breaks: a manager whose turn another project opened calls `send_to_session(child, wait:true)` or `create_session(wait:true)`. The child inherits `forProject` (from `delivery_meta` or `origin_meta`). Its reply to its manager is routed to the other project.
  - Result: the manager stays blocked until `waitTimeoutMinutes` runs out and never gets the answer it asked for.
  - Fix: in `plan_send`, apply origin routing (the case where the chat named nothing) only when `target` is None. At the least, skip it when `s.collab_waits.is_waiting(target, caller)` holds, or when the target spawned or directed the caller (the `replying` predicate in send.rs).
- **L2 [logic, HIGH] Messages are tracked per arrival, not per turn.** `Lifecycle::UserMessage` is published when a message arrives (chat/socket.rs:5505-5546), even when it is queued behind a running turn. `TurnRouting::on_event` (turn_routing.rs:131) adds it to whatever turn is running. Three consequences:
  - (a) A session message from another project that arrives during a turn the user opened sets that turn's `origin`, so the user's own reports in that turn get routed away.
  - (b) A turn T1 (opened by chat A, nothing sent, last words naming project P) ends while message M sits queued. The safety net passes M on to P before the manager has read it. T2 then handles M as well, so M is acted on twice, possibly in two projects.
  - (c) M's own turn has no state, so it gets neither an origin nor the safety net.
  - The design note's "rare ordering lag" understates this: it happens every time a message arrives while a turn is running.
  - Fix: keep a `pending` list per chat. On `UserMessage` while running, or with priority `later`, push to `pending`. On the Stream `turn_started` event, move `pending` into the new turn's state.
- **L3 [logic/data-exposure, HIGH] The safety net's name matching fires on ordinary text.** `names()` (turn_routing.rs:196) treats `-`, `/`, `\` and `.` as word boundaries. So "ppm" matches inside `ppm-rs`, `ppm-cloud`, `github.com/u/ppm/pull/1` and `C:\Users\PC\ppm\src`. Short common words used as project names (`web`, `api`, `docs`) also match.
  - The trigger is ordinary: a child chat reports to its manager, and the manager acknowledges without sending anything.
  - Then the manager's words and the child's report (possibly business content from that project) go to another project's manager. Or, under the default level `assistant`, they land in the Assistant's queue as noise.
  - Fix: pass on only when the mentioned project equals the turn's `origin` project or a `name/NNN` task reference. Treat `-`, `.` and `\` (and `/` unless digits follow it) as word characters. Prefer the longest project name and drop overlapping shorter matches.
- **L4 [logic, MEDIUM] The loop guard only stops two-project ping-pong.**
  - What it checks: `loop_reason` (route.rs:299) looks only at the last hop's `came_from` and at "target → me within the hour".
  - The gap: A→B→C→A passes through `auto` or `forward`. Each hop's text differs, so the duplicate check does not catch it. Only the hourly cap (8) and the pair cap (8) bound it.
  - The `Route` path (a manager calling `send_to_session {for_project}`) skips `loop_reason` entirely (route.rs:320), which makes the forward refusal easy to bypass.
  - Fix:
    - Never auto-pass a turn whose inbound includes `kind: routed` (via `forward`/`auto`).
    - Carry a `routeChain` array in the routed metadata and refuse when the destination is already in it.
    - Run `loop_reason` for `Route` when the caller is a manager.
- **L5 [security, MEDIUM] A turn's origin and its inbound list can be forged.** `TurnOrigin::Session` is the fallback for any message without flags (assistant/full_mode.rs:87-104). Some doors submit raw AI or outside text with no PPM block after it:
  - `assistant/chat_media.rs:34`: the Assistant's `prompt`, sent straight into a Codex chat.
  - `jira/debug.rs:480`: the Jira debug prompt.
  - Through these doors, a forged trailing `<ppm-from-session-v1>` block can:
    - set `forProject`, which reroutes that chat's reports;
    - fake an inbound's project, title and session, which PPM then vouches for under "[PPM] The message(s) that opened…" in `passed_text`;
    - poison `came_from`.
  - Fix: record the origin and inbound at the delivery site (`deliver_collab` callers, keyed by target ids + delivery id) instead of parsing lifecycle text. Or pass a server-only flag (e.g. `_collabBlock`) through `Lifecycle::UserMessage` and ignore blocks that arrive without it.
- **L6 [security, MEDIUM] `forward.from` is not checked.** route.rs:325-330 accepts any known chat of any project, and the receiver reads `forwardedFrom` as the chat that wrote the words.
  - Fix: require `from` to be a chat of the forwarder's own project, or a sender that reached the forwarder (in `ai_messages`, or among the turn's inbound) within the last 24 hours.
- **L7 [logic/authz, MEDIUM] Any chat can now write to another project's manager.** With `for_project`, any chat can do this, including a watch chat that reads untrusted Slack. Before, only managers could, and the sender's own manager was the filter. Design point 8 also means the sender's manager never sees it.
  - Under level `managers`, prompt-injected Slack text can therefore reach any project's manager directly.
  - Fix:
    - Give non-manager routing its own opt-in, or route non-manager senders only when the turn origin or an `about.task` the chat was given names that project.
    - Send the sender's manager a one-line note.
- **L8 [logic, MEDIUM] The `route` header misstates why.** route.rs:131 says "because it names this project", even when the message was routed only because of the turn's origin. The reply hint then points at a manager that never saw the message. Fix: say "because the work it reports on is this project's", or add the reason to the metadata. The TS header in `chat-from-session.ts` must change byte for byte with it.
- **L9 [logic, LOW] `OUT_TOOLS` is incomplete.** turn_routing.rs:31 leaves out ways a manager acts: `ppm_task_create`/`ppm_task_update` (a task in another project), `report_update`, `vault_propose`, and sends made through Bash `ppm` CLI. The safety net then passes on after the manager already acted, so the message goes twice. Fix: count every ppm-sessions tool as "acted" except a read-only list (`session_status`, `*_list`, `*_get`, `ai_messages_read`).
- **L10 [logic, LOW] The user's Telegram task words do not count as the user.** They arrive through `assistant/chat_control.rs:265` with `_origin: "session"`, so their lifecycle origin is "session" and `st.user` stays false. The safety net can fire on a turn the user took part in. Fix: mark those submits (`_fromTelegram`, or detect `<ppm-user-words-v1>`) so that `st.user = true`.
- **L11 [logic, LOW] Size limits are inconsistent.** A routed `send_to_session` text can be up to 24 KB, and an auto pass up to 8000 + 5×4000 characters. `message_manager` allows 4000 (`message_assistant::TEXT_MAX`). On `route_failed`, the whole text goes into the Assistant's wake block. Fix: cap routed text at `TEXT_MAX` (refuse or trim with a note).

## Nits

- **N1** route.rs:72 `parse_about` (with `REF_MAX`) repeats `message_assistant::parse`'s `about` check. Reuse one helper.
- **N2** route.rs:107 `chat_title`'s `clean` closure is a copy of the one in `sender_title`. Extract it.
- **N3** turn_routing.rs:38-39 `BLOCK_START`/`BLOCK_END` duplicate `assistant::forward_blocks::FROM_SESSION_BLOCK_START`/`_END`.
- **N4** turn_routing.rs:135 `turns.clear()` at 2000 entries wipes the origins of running turns, and an entry is created for every user message. Create entries only for origin `session`, and evict the oldest instead of clearing.
- **N5** `plan_send` makes one blocking-pool DB call on every `send_to_session`, even with no `for_project`/`about`/origin. Return early in that case.
- **N6** ai_messages/read_tool.rs:49 note still says "A manager's AI wrote each message"; senders can now be ordinary chats (`from_kind session`).
- **N7** send.rs `call()` logs "send_to_session to  delivered (ok)" with an empty target for a routed send.
- **N8** A call with neither `session_id` nor `for_project` still answers "`session_id` is not a session id." Mention `for_project` in that message.

## TypeScript

- All three routed header leads plus the shared tail in `src/shared/chat-from-session.ts` match `route.rs::header` byte for byte. Both escape with `quote`/`escapeJson` in the same way.
- No strict-mode errors spotted:
  - `v.state` (`unknown`) narrows to its literal values through `===`.
  - The `call.forProject` access sits behind the `tool === "send_to_session"` narrowing.
  - There is no `exactOptionalPropertyTypes`.
  - tests/ is outside tsc's `include`.
- Web test expectations match the readers: `routedToText`, `outcomeOf` `handed_to_assistant`, `fromSessionSenderName`, and the `validateFromSession` rules for `routed`.

## Tests that are missing

The tests do not cover:
- wait + routing (L1);
- a message arriving while a turn runs (L2);
- `ppm-rs`, URL or path mentions (L3);
- a three-project loop, or `Route` from a manager (L4);
- a forged block through a door without a PPM block (L5).

## Unresolved questions

- Is design point 8 (the sender's own manager hears nothing about a routed message) still wanted, now that L1/L7 show its cost?
- Should the safety net stay heuristic at all, or only fire on a task reference or the turn's origin project (L3)?
