# SDK host: step 5 (UserPromptSubmit)

Branch `sdk-host-step5` from `1a94af19` (step 4 as approved by review a35c4c05). Plan row: `sdk-host.md` §6, step 5.
Everything new runs only with `ai.claude_sdk_host` on; with it off a chat turn names its turns exactly as before.

## Commits

| Commit | What |
|---|---|
| `fa9a0a17` | Review of step 4: a Stop through the host returns at once, and a CLI ignoring SIGTERM is SIGKILLed after 3 s (`groupGraceMs: 3000`), not the host's 20 s. TS `abortQuery` does not wait either. |
| `2a832042` | Review of step 4: the §5 env test says what TS does. A key in the server's env reaches the CLI; only the project's `.env` is kept out. |
| `e87cd192` | Step-8 note: on Windows a host kill ends only the CLI's PID; the VM run checks the MCP servers it started. |
| `90bfc475` | Step 5: the `UserPromptSubmit` hook and a port of `PromptTurnBinder`. |
| `112aa6d2` | Fix found by p5-chat (switch on): the message after a Stop lets the stopped CLI finish exiting. |

## What was built

- **Hook.** `host_hooks()` adds `UserPromptSubmit: [{callbacks: ["prompt-turn"]}]`, which is TS `buildToolHooks`' entry
  (no matcher). The host calls Rust back as a `hook_callback` with `callback_id: "prompt-turn"`.
- **Binder (`chat/prompt_turn_binder.rs`).** A port of `claude-prompt-turn-binder.ts`.
  - `register` is called for every push to the CLI: the first message, a steered message and a retry's re-send. It
    keeps at most 32 per session, and stores the text with the shared context stripped and trimmed.
  - `bind` checks `TURN_ID_RE`, then picks the oldest matching push (exact match, then prefix). Re-sends of the same
    browser message go with that turn.
  - `forget` runs on a Stop (TS `abortQuery`), on a fresh CLI (TS: the subprocess ended), and before a retry
    re-sends (TS's retry does the same).
- **Turn loop (`chat/socket.rs`).** Through the host, the hook's answer is the turn's `turn_started`:
  `{turnId: prompt_id, clientMessageId}`. It goes to the trace, `preview.turn_id`, schedules, card follow-ups and
  `turn_bindings::bound`, as TS's `rememberTurnBinding`.
  - Rust's own synthetic `turn_started` (its uuid at turn start, a random one in the trace) is sent only with the
    switch off.
  - Prompts PPM did not push (task notifications, the continue nudge) announce nothing, as in TS.
- **Not ported.**
  - `has` / `isMessageQueued`: Rust's own queue answers that.
  - Forgetting when a link is dropped: TS's comment says it would clear registrations of the next subprocess. Rust
    forgets on a fresh CLI instead.

## The Stop and the next message (`112aa6d2`)

After `fa9a0a17` a Stop no longer waited for `query.close`. The next message reopened the session while the stopped
CLI was still exiting on SIGTERM. Rust's no-overlap rule (`ensure_session_free`, §3) then SIGKILLed that CLI before it
had written the stopped turn, so p5-chat (switch on) lost the prompt "slow fixture answer" from the history. TS's next
query never kills the previous CLI.

The fix:
- A Stop still returns at once.
- The session's next open waits for that close to be answered before the no-overlap check, at most 5 s (8 s since the follow-up below). The close is
  answered when the CLI exits, or when the grace kill fires (3 s at first; 7 s since the follow-up below).
- A dropped link's close is tracked the same way.

Test `the_next_open_lets_a_stopped_cli_finish_exiting`: a CLI that takes 1 s to exit on SIGTERM exits on its own. It
is red without the wait.

## Tests

- `cargo test -p ppm-server` (12G, at `90bfc475`'s code): 2225 passed, 1 failed, 1 ignored. The failure was the
  Stop test, whose fake CLI still exited when its input closed; that was fixed before `fa9a0a17` was committed.
  - After `112aa6d2`, `claude_host` (5 tests) is green.
  - Binder: 3 unit tests.
  - `claude_host`: the hook entry; a Stop returning at once with the kill at 3 s; the next open after a Stop.
- `cargo test -p ppm-sdk-host` (8G): green (the fake CLI gained `FAKE_CLI_TERM_DELAY_MS` and stays alive once its
  input closes).
- Paired suites against TS d9655127, binary `112aa6d2`, ports 8423/8425:

| Suite | off | on |
|---|---|---|
| basic-turns, p8-assistant-task-restart, p8-assistant | pass | pass |
| p5-chat (`turn_started` with `clientMessageId`) | pass | pass (red before `112aa6d2`) |
| p8-trace, p8-digest, p10-account-switch (read `turn_started`) | pass | pass |
| p6-chat, p6-controls, p15-warm-cli, basic-chat-send, basic-chat-status, p8-allowed-tools, p15-smart-approval-core, p8-remembered-approvals, basic-file-changes, basic-provider-file-capture, p2-chat-mode, p8-shared-context, p15-memguard, p8-tab-tools, p8-spec-mcp, p9-db-mcp, p9-design-mcp | pass | pass |
| p5-approval | fail at :87 | the same; red on step 4's binary too |
| basic-approvals | 6 fail (`GET /api/approval-rules`) | the same 6; red on step 4's binary too |
| p8-assistant-persona | fail at :506 | the same; red on step 4's binary (010495d3) too, off and on |

  p8-assistant-persona: in `afterNoopCold`, Rust answers `coldStart: true, coldReason: "options_changed"` where TS
  answers `false, null`. The difference is not in the host path and predates step 5.

## Notes

- `sdk-host.md` §5 says the cache-TTL reader uses the same env function. It does not: `credential_cache_ttl_ms` is a
  separate reader with the same precedence.

## Follow-up: the grace follows the SDK (`sdk-host-step5-fix`)

- The next-open test was flaky (4/10 red on 7db8eefa, 6/10 on 74028173). The SDK SIGTERMs a closed CLI only 2 s after
  `close()`, and the fake then took 1 s, so it exited exactly at the 3 s grace kill. The fake took 100 ms after that.
- The grace itself then followed TS (card 996503c4): the group is killed at the SDK's own 7 s (SIGTERM at 2 s,
  SIGKILL 5 s later), never before, and the next open waits at most 8 s. A Stop still returns at once. Test: a CLI
  taking 1.5 s after SIGTERM exits on its own, where the 3 s grace killed it.
