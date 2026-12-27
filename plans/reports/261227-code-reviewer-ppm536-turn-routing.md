# Code review: ppm/536 turn routing (ea9f9e974 vs 52f2706a4)

TL;DR: no compile or clippy problems found by reading. The fix does what it says for the 27/12 incident, and the regression tests really fail if the old behaviour comes back. One real leftover hole: a turn's state covers queued messages, so a message naming Pex that arrives mid-turn can still send an answer to the manager's own chat to Pex. One design limit: an answer to a third project's question gets passed to the project the question named. Cargo was not run (not allowed on this machine).

Scope: turn_routing.rs (+230/-82), route.rs (+22), cross_project_routing_tests.rs (+112), docs/architecture/ai-messages.md (+1). Also read: create.rs origin_meta, route.rs deliver/loop_reason/to_assistant, message_manager.rs, ai_messages/store.rs, chat/socket.rs publish_end/publish_user_message/deliver_collab, plog.rs.

## High

### H1. A turn's state covers queued messages, so a message the manager has not read yet can pick the target (real, needs the timing to line up)
- `turn_routing.rs:212-247`: `UserMessage` is sent when a message **arrives** (`socket.rs:5718`, `claim_on_arrive(..., running, ...)`), so a message queued behind a running turn is added to that turn's `inbound`.
- `turn_routing.rs:257-266`: the state is cleared only when `turn_still_running` is false. That flag is `self.queue_ready()` (`socket.rs:5683`). Two consequences:
  - (a) Queue ready: the state covers T1 + T2. `final_text` is only T2's words, but `named_targets` (`:346`) reads the `forProject`/`about.task` of every message in the whole span.
  - (b) Queue not ready when T1 ends: the state is dropped with message B in it, and B is judged against T1's words before the manager has read B. T2 (B's own turn) then has no state, so it gets no origin and is never looked at.
- Failure scenario, same shape as the incident:
  1. The affiliate-video manager's turn T1 is opened by its own child's report ("thumbnail 14 done").
  2. While T1 runs, the Assistant (or the PPM manager, `about.task "pex/3"`) sends it B: "Pex needs the render box tonight".
  3. T1 ends with "render video 13 dời sang 22:00 để nhường máy cho Pex", sending nothing.
  4. `named_by(B)` gives pex, and the words name Pex. The answer to the manager's own chat is passed to Pex's manager (`via auto`), with B attached.
- Fix: tag each `Inbound` with the turn it arrived in, and let `named_targets` use only messages the ended turn actually read. At minimum, drop the inbound of messages that arrived while the turn was running (`opens == false`) from target selection. Add an integration test with `turn_still_running: true` between two `turn_ends`.

## Medium

### M1. An answer to a third project's question is passed to the project the question named (design limit, real)
- `named_targets` checks that a message named project X and the words name X. It cannot tell "this is X's work" from "an answer that mentions X".
- Scenario: the PPM manager asks nxsys "is the build box free for pex/12?". The nxsys manager answers in plain words "Máy rảnh, Pex cứ dùng." PPM passes it to Pex's manager.
- The Auto header (`route.rs:136`) tells Pex "that manager ended its turn saying this is this project's work", which is false.
- The PPM manager, who asked, gets nothing.
- The new test `a_turn_reached_by_a_message_naming_a_third_project_is_passed_there` only covers the "là việc của Pex" wording.
- It is narrower than before and within the owner's rule ("named explicitly"), but it is the same kind of misroute. Options:
  - also require that no message in the turn came from a project other than the named one and the manager's own; or
  - give the Assistant the third-project case instead of delivering it.

## Low

- **L1. Short project names can now match** (`turn_routing.rs:45`, `MIN_NAME_CHARS` removed). Once any message named a 2-letter project (`forProject: "ai"`), the word "AI" anywhere in the last words is enough. Consider keeping the length floor for the word check.
- **L2. Log line details.**
  - The `$con` passed to `plog!` is the full session id (`turn_routing.rs:413`, `route.rs:317`), and in console (non-record) mode `emit` prints it as the line prefix (`plog.rs:135`), so the full id still appears.
  - A block with no `sessionId` logs "named by chat  (...)".
  - The `about.task` text is logged as written (validated only as a "short id"), so it may contain control characters.
  - When the net declines (the incident path) nothing is logged. That meets the requirement as written, but a debug line would help the next investigation.
- **L3. One pass can log two lines.** On a loop refusal, `deliver` also logs "auto to X refused: loop" (`route.rs:417`).

## Checked, no issue

- **Compile.**
  - `registered` closure (`:330`) only captures `&[String]`, so it is `Copy`. `and_then(registered)` followed by `registered(name)` compiles.
  - `why` in `plan_send` borrows `for_project`/`origin` before they move into the closure.
  - `about` is `Option<Map>`, so `contains_key` exists.
  - `Origin`/`Inbound` are built only in turn_routing.rs (prod `:172/:177/:232`, tests). No destructuring elsewhere.
  - `create.rs:215/651` → `origin_meta` reads only `project`/`task`.
  - No remaining references to `mentioned`/`MIN_NAME_CHARS`. All new fields are read (`from_chat` in route.rs, `by_chat`/`how` in the log).
- **No wrong `forProject` reaches the Assistant.**
  - Every routed message (`route`/`forward`/`auto`) carries `forProject` = the receiver's project (`about_for`, `route.rs:345`), so `named_by` returns the receiver's own project and it is skipped. The incident's second hop now gives `None`.
  - `named_by` prefers `forProject` and never falls back to `about.task` once it matched, which is the safe direction.
- **Adding "pex" to `world()` breaks nothing.**
  - No older test's words name pex.
  - The last assertion of `two_managers_cannot_pass_a_message_back_and_forth` is still met by the refused forward's `route_failed` row (`route.rs:416`), not by pass_on.
  - `message_manager` does not check that `about.task` exists (`message_assistant.rs:47`), so `pex/12` works.
- **Tests would catch the old behaviour coming back.**
  - The old `mentioned` path would fail `a_manager_whose_words_alone_name_another_project_is_not_passed_on` (ppm), `an_answer_to_the_managers_own_chat_that_names_a_project_stays_home` (pex, only because world now has pex), both hops of the third-project test, and the changed `two_managers` assertion.
  - The new unit tests call the new `named_targets`, so they guard the new rule rather than the old one.

## Gaps in the tests
- No test where `turn_still_running: true` joins two turns (H1).
- No test where the Assistant's `send_to_session` with `for_project` reaches a manager (a non-routed block whose `forProject` ≠ the receiver's project, the main path that now makes a target).

## Unresolved questions
- Is a pass to the third project wanted when the asker was a different project (M1), or should that case go to the Assistant?
- Can `queue_ready()` be false while a delivered "next" message is waiting (paused queue, mode mismatch)? If so, H1 case (b) also loses B's own origin.

**Status:** DONE_WITH_CONCERNS
**Summary:** It compiles by reading, the incident is fixed, and the tests are real. The queued-message span (H1) can still route an answer to the manager's own chat to a project that only a message read later named.
