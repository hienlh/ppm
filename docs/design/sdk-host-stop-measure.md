# SDK host: Stop mid-turn, SIGTERM at 100 ms or the SDK's 2 s (measurement, no code change)

The question (reviewer of `sdk-host-perf`, PM's ruling 2026-12-05): with `ai.claude_sdk_host` on, a Stop mid-turn
closes the query, the SDK ends the CLI's input and sends SIGTERM only 2 s later (`sdk.mjs`, `jXe = 2000`), and Rust
waits for that exit before it opens the next query (`wait_for_close`, no two CLIs on one session). So the next
message waits about 2 s. Would SIGTERM from the host 100 ms after the close leave the same transcript? The rule: make
the change only if (ii) writes exactly what (i) and (iii) write.

## Method

`sdk-host-stop-measure/driver.ts`: the real CLI bundled with SDK 0.3.322 (the TS reference's and the host's), a
fake API (`fake-api.ts`, port 8433), a scratch `HOME`/`CLAUDE_CONFIG_DIR`, the SDK's `query()` on streaming input with
a detached spawn (as both the host and TS spawn). One turn, Stop 1 s into it, then the next message resumed on the same
session:

- (i) `rust2s`: `close()` (input ended), wait for the CLI to exit, resume. ppm-rs today (`queries.ts` `close`,
  `claude_host.rs` `wait_for_close`).
- (ii) `rust100`: the same, plus SIGTERM to the CLI 100 ms after `close()`.
- (iii) `ts`: `close()` and resume at once, the old CLI still alive. TS d9655127: `abortQuery` (`controller.done()`,
  `query.close()`), and the next message starts a new streaming query without waiting.

Two scenarios: `stream`, Stop while the answer streams (one delta per 100 ms); `tool`, Stop while a Bash `sleep 8`
runs. `norm.py` groups the runs by transcript, record by record (type, parent by index, content blocks), with ids and
times left out. Three runs of each, plus a fourth of `tool` from the committed copy.

## Results

Wait before the next query opens / Stop to the next API request, ms (all runs):

| | stream | tool |
|---|---|---|
| (i) 2 s | 2012–2013 / 2189–2192 | 2118–2123 / 2281–2302 |
| (ii) 100 ms | 112–114 / 288–291 | 219–221 / 369–398 |
| (iii) TS | 1–2 / 173–179 | 1 / 172–181 |

The CLI exits 143 on SIGTERM in every case: at ~2010 ms (stream) or ~2120 ms (tool) in (i) and (iii), at 110 ms or
220 ms in (ii). With a tool running it takes ~120 ms after SIGTERM to exit.

Transcripts: (i) and (ii) are identical in both scenarios, in every run. (iii) differs from both:

- `stream`: the same conversation, but the old CLI appends `last-prompt` and `cost-state` records after the second
  turn's.
- `tool`: the resumed CLI finds the tool call unanswered and writes its own result, `[Tool call interrupted: the session
  ended before this call's …]`. The second turn goes on from that. About 2 s later the old CLI appends its own result,
  `Exit code 137`, as a second child of the same `tool_use`, i.e. a dead branch at the end of the file. In (i) and (ii)
  the old CLI's `Exit code 137` is the only result and the second turn's request carries it.

## Conclusion

The condition is not met: (ii) matches (i) but not (iii). (iii) differs from (i) just as much, and for the same reason,
which is the wait for the old CLI (Rust's no-overlap rule), not when SIGTERM is sent. Nothing changed; numbers reported
to the PM.

## The change (branch `sdk-host-stop-100ms`, PM's ruling 2026-12-06)

On those numbers the PM chose (ii): SIGTERM at 100 ms keeps the transcript of (i) and brings the wait close to TS's.

- **Host** (`queries.ts` `closeQuery`): `query.close` takes `sigtermAfterMs`. A CLI still running that long after
  `close()` is sent SIGTERM, to its pid, as the SDK's own SIGTERM is. Without it the close is as before.
- **Rust** (`claude_host.rs`): a Stop (`HostLink::close`) and a dropped link (`Drop`) send `sigtermAfterMs:
  STOP_SIGTERM_MS` (100). `finish` (a query whose input ended normally, its CLI already exiting) does not.
- **Unchanged, and why:**
  - `CANCEL_GRACE_MS` (7000, the group SIGKILL) stays the SDK's 7 s. A CLI that ignores SIGTERM is still killed then.
    One that honours it now has 6.9 s to finish writing instead of 5.
  - `CLOSING_WAIT` (grace + 1 s) bounds the wait only for a CLI the grace kill ends, which is unchanged.
  - `ensure_session_free` (the no-overlap rule) is untouched. It runs after the close is answered, as before.
- **Not on Windows:** there `process.kill(pid, "SIGTERM")` is TerminateProcess, a hard kill the CLI cannot finish
  writing under, and nothing here was measured on Windows. The SDK's 2 s stays.

Tests:

- `ppm-sdk-host/tests/query_ops.rs` `a_stop_s_close_sigterms_the_cli_at_100_ms_where_the_sdk_waits_2_s`. Through the
  real host, the close with `sigtermAfterMs: 100` is answered at ≥ 90 ms and < 1 s, and a plain close at ~2 s; both
  CLIs exit on their own SIGTERM. Without the host's kill it fails at 2.005 s.
- `claude_host.rs` `the_next_open_lets_a_stopped_cli_finish_exiting`. The fake takes 1.5 s to exit on SIGTERM, so
  the open after a Stop must wait 1.5–1.95 s: past the CLI's own exit, before the SDK's 2 s. Without
  `sigtermAfterMs` on the Stop it fails at 3.53 s.
- `a_stop_returns_at_once_and_kills_a_cli_ignoring_sigterm_at_the_sdk_s_seven_seconds` is unchanged and green: the
  SIGKILL chain is intact.
- `ppm-sdk-host/tests/stop_measure.rs` (ignored; how to run it is at its top). The measurement above, through the
  real host.

Remeasured through the real host (`stop_measure.rs`, real CLI, 3 runs per scenario):

| | wait before the next open, ms | Stop to the next result, ms |
|---|---|---|
| stream, plain close (i) | 2012–2014 | 2170–2209 |
| stream, `sigtermAfterMs: 100` | 113–114 | 300–307 |
| tool, plain close (i) | 2123–2126 | 2306–2311 |
| tool, `sigtermAfterMs: 100` | 223–225 | 396–405 |

All twelve host runs and the twelve SDK-level (i)/(ii) runs above group into one transcript per scenario (`norm.py`).

Suites, binary built from this change, switch off then on: p5-chat (29 s / 29 s), basic-chat-send, all 26 p10 suites
and p15-memguard (10 s / 10 s) pass both ways. Three failures, none from this change:

- p2-chat-mode fails at "raise … the card" both ways, and the same on the step 7 binary. This is the suite's own race
  with TS's teardown, fixed in the suite on another branch.
- p10-vault fails "PUT /api/settings/ai enable vault tools" both ways, and the same on the step 7 binary.
- p10-speech failed once with the switch on, on a download progress count (`receivedBytes` 20480 vs 32768). It
  passed when run again in both positions.

`cargo test -p ppm-server`: 2253 passed, 0 failed. `ppm-sdk-host` `query_ops`: 10 passed.
