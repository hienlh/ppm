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
