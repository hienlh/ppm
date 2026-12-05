# SDK host: why the switch made three suites slower

Branch `sdk-host-perf` from `56ec81c8` (step 6). Asked after step 6's results: with `ai.claude_sdk_host` on, p8-digest took
59 s against 11 s, p10-account-switch 87 s against 49 s and p15-memguard 20 s against 10 s.

## Cause

`FrameWriter.pump()` in the host (`scripts/sdk-host/frames.ts`) could leave a frame queued with no pump running.

- The writer noted that it had stopped pumping in a `.finally()` on the pump's promise, a few microtasks after the loop
  had found the queues empty.
- A frame sent in between saw a pump "running", queued itself, and was written only when the next frame started a pump.
  On a quiet host the next frame is often Rust's `host.ping`, every 10 s.
- The answer to `query.close` hits that window. The host sends the CLI's `exit` event and then, a few microtasks later,
  the answer to `query.close`, which was waiting for that exit. Since step 5, the next open of the session waits for
  that answer (`wait_for_close`, at most 8 s), so a chat reopened after a close waited up to the next ping.

Measured with timing logs on both sides (debug only, not committed), p15-memguard with the switch on:

| | ms |
|---|---|
| Rust sends `query.close` | 0 |
| the host receives it | 0 |
| the CLI exits (it exits when its input closes) | 8 |
| the host's `close()` returns | 8 |
| the answer is written to the host's stdout | 3642 |
| Rust receives the answer | 3642 |

The write came in the same millisecond as the answer to the next `host.ping`. Across p10 and p15, every late answer
landed on the run's ping phase.

Any frame could be held this way, not only that answer. It was the visible case because a reopen waits on it.

## Not the cause

These were checked in the same logs, with the switch on:

- **(a) The UserPromptSubmit hook.** 19 `prompt-turn` hooks were answered by Rust within 1 ms of reaching it.
  - The digest fixture's 5 s wait was never hit.
  - Rust's turn loop reads the hook whenever it arrives.
- **(b) The SDK's grace.** No CLI in these suites needed SIGTERM: each exited 5–8 ms after its input closed. The time
  was spent after the exit, in the writer.
- **(c) Restarts.** `query.open` answered in 1–13 ms, the spawn included.
- **(d) `ensure_session_free`.** It took 0 ms all 38 times, so no zombie was waited on.
- **p8-digest was never slower.**
  - The suite arms the digest for the next UTC minute at least 4 s ahead, so its run time depends on the second at
    which it gets there (4–64 s).
  - Without that wait it takes 7.1–7.3 s with the switch on or off.
  - From the digest firing to the suite seeing it took 440–475 ms either way.
  - The 59 s and 11 s were two different clock phases.

## Fix

`pumping` is cleared inside `pump()`, in a `finally` around the loop, in the same step that sees the queues empty. A
frame sent a microtask later starts a pump of its own.

## Tests

- `frames.test.ts`, "a frame sent in the microtasks after the last write is still written": a second frame sent 0–12
  microtasks after the first one's write must be written. Red before the fix (the frame never went out), green after;
  all 14 tests of the file green 5 runs in a row.
- `query_ops.rs`, `a_close_is_answered_as_soon_as_the_cli_has_exited`: 10 rounds of open, a turn, then close against
  the fake CLI, which exits when its input closes. Each close must be answered within 1 s. Red before the fix (round 0,
  9.97 s: the ping), green after.
- `query_ops.rs`, `a_prompt_hook_goes_round_the_host_at_once_on_every_turn`: 10 turns. Each turn's UserPromptSubmit
  hook goes from the fake CLI through the host to Rust and back. The test requires:
  - the call reaches Rust within 1 s;
  - the CLI, timing its own ask, has its answer within 1 s;
  - the turn is over within 2 s.

  It was green before the fix as well. It guards suspect (a), which this work ruled out.
- The fake CLI asks its UserPromptSubmit hooks before a turn, as the CLI does, and reports how long each took.

## Suites

Against TS d9655127, ports 8423/8425. The Rust binary is `6813ef39`: this branch changes no server code, only the
host's script, which a suite reads from the checkout. Before means the host at `56ec81c8`, after means this branch. Three
runs of each, in seconds.

| Suite | before, off | before, on | after, off | after, on |
|---|---|---|---|---|
| p10-account-switch | 49, 49, 49 | 76, 69, 77 | 49, 49, 49 | 49, 49, 49 |
| p15-memguard | 10, 10, 10 | 21, 20, 20 | 10, 10, 10 | 10, 10, 10 |
| p8-digest, whole run | 23, 31, 23 | 47, 61, 61 | 61, 61, 61 | 22, 61, 61 |
| p8-digest, without the wait for the minute | 7.1, 7.3, 7.2 | 7.2, 7.1, 7.1 | 7.1, 7.1, 7.1 | 7.1, 7.1, 7.1 |

p8-digest's whole run follows the clock, both before and after and with the switch either way. After the fix, the
switch-off runs took 61 s as well.

All runs passed.

With the switch on and the fix in place, the instrumented binary saw every reopen after a close wait 0–5 ms, against
3.5–8 s before (p10: 5.2, 6.3 and 8.0 s, the last the 8 s cap; p15: 3.5 and 6.8 s).

## The reviewer's 100 ms SIGTERM

Not needed for these suites: their CLIs exit on their input closing, and the reopen now waits 0–5 ms.

It would matter only for a Stop in the middle of a turn. There the real CLI 2.1.322 exits only on the SDK's SIGTERM,
2 s after the close (measured for step 6). The next message then waits about 2 s, where TS does not wait. This is
unchanged and not measured further here. Whether to SIGTERM sooner is left open, along with checking that a stopped
turn's transcript is still written in full.
