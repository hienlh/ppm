# ppm467 heavy-job queue — code review (b2d536b9a..2de7f77c8, ppm-server)

Date: 2026-12-25 (Asia/Saigon). Reviewer: code-reviewer. Read-only. No cargo run (forbidden on this machine), so the compile and test claims below come from reading the code only.

## TL;DR
- The queue itself (`Ledger`) is sound. Its sync lock is never held across an await, it serves jobs in arrival order, the low-memory refusal still works as before, and the settings tiers are right (raising the limit needs a card, lowering it does not).
- The weak part is **lease lifetime**. A lease is released only when the call's result comes back. Several real flows take a lease for a call that never runs, or check the same call twice. With the default limit of 1, one stuck lease stops every heavy job on the machine until the chat's loop ends or 2 h pass.
- Also: process counting double-counts one job, so a limit above 1 barely works. Python name matching has false positives that can block the queue for good. Refusal text carries unscrubbed command lines. Codex coverage is narrower than "every chat". The memory floor can still be lowered from a chat without a card (that door is older than this change).

## Scope
- Files: `memory_guard/{heavy_queue,heavy_gate,heavy_git_hooks,heavy_kind,heavy_python_ml,mod}.rs`, `assistant/{heavy_queue_tool,settings_ai_more,system_tools,tool_policy}.rs`, `system-tools.json`, `chat/{socket,prepare}.rs`, `main.rs`. About 3.2k diff lines.
- Context read: `basic/file_changes/capture.rs` (the hooks run in parallel), `basic/settings_config.rs`, `cli/slice_d/settings.rs`, `vault/scrubber.rs`, and the Claude and Codex loops in `socket.rs`.

## Critical

### C1. In Bypass, a hard-limit card checks the same call twice, so the command blocks on its own lease and is refused
- Where: `chat/socket.rs:8120-8138` (the `heavy-gate` hook, Bypass) and `socket.rs:7542-7558` (the check after a card is approved), with `PendingClaudeApproval{hook:true, limit_hook:true}` at `8489-8497`.
- The CLI runs `heavy-gate` and `hard-limit` **in parallel** (`capture.rs:17-29`):
  1. `heavy-gate` admits lease L1 for call X.
  2. `hard-limit` shows a card. The user approves it.
  3. Line 7542 calls `check()` again for X. That check sees `active=1`, which is its own L1, against the limit of 1.
  4. It holds, and after 5 min it is refused: "still behind a … in chat <self>".
- X never runs, so L1 is never released by a result. L1 also holds the machine's only slot while the card waits and during those 5 min.
- Old code: the 30 s start-up lease ran out, so the second check passed. **This is a regression.**
- Fix: make `check` idempotent per `(session, call_id)`. If a lease for that call already exists, return `None` at once. If a waiter for it is already queued, join it. Also skip the 7542 re-check when `entry.limit_hook`, because the `heavy-gate` hook already covered Bypass.

## Important

### I1. Leases taken for calls the CLI has already given up on are never released (machine-wide block)
- `check()` keeps waiting after the CLI stops waiting. When it admits later, the lease belongs to a call that will never send a result. Paths:
  - **Interrupts** at `socket.rs:7371` and `7651` (grace interrupt, "Send now"). These send `interrupt` but do not bump `gate_gen` or fire `gate_cancel`. A queued check then admits for an aborted call. The loop goes on into the steered turn, and the orphan lease blocks every chat, this one included, until the loop ends or `LEASE_MAX_MS` (2 h) passes.
  - **CLI respawn in the same loop** (`7305-7309`). Results with a stale generation are dropped at `7166`. A check that admitted just before keeps its lease, and the old CLI's calls never return a result.
  - **Codex**: a turn interrupted while its request waits in `heavy_waiting`. `item/completed` may arrive before the admission, and the later admission is then orphaned. Codex account switch (`9630`): leases already admitted for the old app-server are never released, because its `item/completed` never arrives.
  - **Nested subagents**: their tool results are not streamed to stdout (that is why `nested_spy` exists), so their leases wait for the loop to end.
- Fix:
  - On `call_finished`/`task_ended` for a call with no lease, leave a short-lived marker and drop any waiter for that `(session, call_id)`, so it is never admitted.
  - On interrupt and respawn, bump `gate_gen` and fire cancel, or call `release_session`.
  - When a result is discarded as stale, release the call's lease.

### I2. In Bypass, a hard-limit card holds the slot while the user decides
- The same parallel-hook issue as C1, even without the second check. L1 is taken by `heavy-gate` while the `hard-limit` card waits, which can be hours. Other chats are refused after 5 min each. The old 30 s lease did not have this effect.
- Fix: in Bypass, when `limits_in_bypass` is on and `fixed_hard_limits` is not empty, let `heavy-gate` answer `{}` and do the heavy check after the approval (as at 7542). Or check the hard limits first.

### I3. Running processes are double-counted, so `heavy_max_parallel > 1` hardly works
- `Ledger::outside` (`heavy_queue.rs:236`) lets each lease claim **one** process **of its own kind**. In practice one job shows up as several processes:
  - The Claude Bash wrapper (`bash -c "... bun test ..."`, and `python -m pytest/whisper` likewise) matches the process patterns.
  - On Windows, `npx tsc` gives both `.bin\tsc.cmd` and `typescript\bin\tsc`.
  - `npm test` / `pnpm typecheck` leases are kind `ScriptGoal`, but the process is `TestRunner`/`TypeCheck`, so it is never claimed.
- Result: one job counts as 2 or 3 "active" jobs, and `outstanding_mb` holds its estimate twice while it starts. With a limit of 2, a second job almost never starts. With 1 the count is harmless, but the "room" maths is too strict.
- Fix: let a lease claim every process that started after `admitted_at` (keep a pid map with first-seen times), whatever its kind. Drop processes whose parent pid is in the same group, or collapse shell wrappers (`bash -c`, `cmd /c`, `.cmd` shims).

### I4. Python model matching can block the queue for good
- `heavy_python_ml.rs:26`: script-name words are matched as substrings.
  - `train` matches `constraint_check.py` and `restrain.py`.
  - `transcri` matches `parse_transcript.py`, which is likely common around PPM's own session transcripts.
  - `infer` matches `type_inference.py`.
  - Each of these is classed `PythonMl` with an 8 GB estimate. With a 10 GB floor, any `python parse_transcript.py` under 18 GB free is **refused at once** as "no room".
- `PROCESS_PATTERNS` (`heavy_python_ml.rs:166-170`):
  - Pattern 4 matches any long-lived `python …transcript….py` or `…\whisper-tools\app.py` service.
  - Pattern 2 matches any process with a `\whisper` path argument, for example `code D:\Projects\whisper`.
  - Each of these becomes a permanent "outside" job. With the default limit of 1, every heavy job on the machine is refused after 5 min, for as long as that process lives.
- Fix:
  - Match whole words in file names (`(^|[_\-.])(train|transcribe|infer)(_|-|\.)`), and leave out `transcri`/`infer` as plain substrings.
  - Limit process pattern 2 to an executable position (`^"?…[\\/]whisper(\.exe)?"?\s`).
  - Give a time limit to outside processes that have run past their kind's ramp for, say, 2 h. They are long-lived services, not jobs.

### I5. Refusal text shows unscrubbed command lines of other processes (requirement 8)
- `heavy_queue.rs:280`: `running_text` adds `pid {}: {cmdline}` from `heavy_processes()`, which is not scrubbed. That text reaches the chat as the Claude hook's deny reason and as the Codex `turn/steer` text.
- These are command lines of other projects' processes and of terminals, for example `--hf-token hf_…` or `API_KEY=…`. The old gate leaked the same way, but the requirement now forbids it.
- `heavy_queue_tool.rs:55` scrubs **after** `heavy_processes` has already cut each line to 300 characters, so a secret that straddles the cut is not matched.
- Fix: scrub with `scrub_command` plus `vault.scrubber.scrub(_, None)` inside `heavy_processes()`, before shortening. Or show only `pid` and `kind` in refusal text.

### I6. Codex gating covers less than "every chat"
- `socket.rs:9372`: `codex_guard_only` is true only when the machine guard is on **and** "limits also in Bypass" is off **and** the mode is Bypass. That leaves these Codex paths with no heavy gate:
  - Bypass with hard limits on (the Smart path and the card path).
  - Every mode other than Bypass (cards the user approves, Smart allow, remembered rules).
  - Bypass with the machine guard turned off (Codex never asks PPM).
- Only the process scan sees those jobs, and only kinds it recognises. This meets requirement 6 as worded, but not requirement 1.
- Fix: run `heavy_queue::shell_request` / `check` in the Codex allow paths too (after a card is approved, after Smart allow, after a rule match), the way Claude's 7542 and 8382 do.

### I7. The guard can still be loosened without a card (requirement 7)
- `heavy_max_parallel` is correctly left out of `ppm config set` (`settings_config.rs:222-242`) and out of `ppm ai set` (`cli/slice_d/settings.rs:441-456`).
- But `PUT /api/settings/ai` (`chat/prepare.rs:480-484`) accepts `{"heavy_max_parallel":8}` from any holder of the token, with no card. A Bypass chat can `curl` it.
- Older door: `ppm ai set memory_block_free_gb 0` and `ppm config set ai.memory_block_free_gb 0` work **from an AI chat**, because the key is neither in `EXPOSURE_AND_PERSISTENCE_KEYS` nor in `EXPOSURE`. With this change a floor of 0 also turns off the room check (`heavy_queue.rs:318`, `fits = true` when `block_gb <= 0`).
- The `heavy_queue` tool description tells the Assistant that lowering the floor "asks on a card". That is true only for `settings_set`.
- Fix: add `ai.memory_block_free_gb` and `ai.memory_warn_free_gb` to the AI-chat refusal lists of both CLIs. Make the HTTP route refuse loosening values of guard keys (`heavy_max_parallel` up, floor down) when the request comes from a chat.

### I8. A big estimate is refused at once and can become impossible to run (design risk, change of behaviour)
- `heavy_queue.rs:324`: when nothing else runs and `free - estimate < floor`, the job is refused at once.
  - `cargo` and `PythonMl` (8 GB) with a 10 GB floor need 18 GB free.
  - `ScriptGoal`/`TestRunner` (4 GB) need 14 GB.
- Before, anything at or above the floor could start. On a machine whose free commit rarely reaches floor + estimate, these jobs are refused every time, and `memory_wait` with that many GB never fires before it expires.
- **Needs a decision from the user**, not a code fix. Options: cap the extra margin at a fraction of the machine's commit limit, or admit a job that does not fit when nothing else runs but log it.

## Minor
- **M1** `heavy_queue.rs:477-478`: `InQueue::drop` skips `leave_queue` when the mutex is poisoned. A dead waiter then stays first in line and every later job is refused. Elsewhere `lock()` uses `into_inner`. Use it here too.
- **M2** `heavy_queue.rs:570`: `notified()` is created after the decision and after the lock is released. A release in that gap is missed, and the job waits up to 15 s more. Fix: create the `Notified` future, `enable()` it, then decide.
- **M3** `heavy_queue.rs:511`: if the classification task fails (panic or JoinError), `.ok().flatten()?` lets the command run with no lease. If the machine reader fails, the result is `(None, [])`, so only leases are counted. Both fail open. Log it at least, and treat a failed classification as heavy (fail closed).
- **M4** `heavy_git_hooks.rs:190` `read_capped` reads the **whole** file, then cuts it. `heavy_python_ml.rs:102` reads the whole file again when the text is not UTF-8. A FIFO or device file named like a hook or script blocks a blocking thread forever: the hook then waits up to the CLI's 600 s, and the command runs ungated. Fix: `File::open(..)?.take(MAX)`, and require `metadata().is_file()`.
- **M5** `heavy_git_hooks.rs:43-44`: plain `rebase`, `cherry-pick` and `revert` commit through the sequencer, which passes `-n`, so they skip `pre-commit` and `commit-msg` unless editing (`reword`, `-e`). The table counts them as always run, so they are wrongly heavy (fails closed). Medium confidence; check against git's `sequencer.c`. `git pull` (merge hooks, `post-merge`) is not covered.
- **M6** `socket.rs:7543`: the check after a card is approved uses the chat's root folder (`hook_cwd: None`), not the Bash tool's current folder. After a `cd` in an earlier call, git hooks and script imports are read in the wrong folder. Store the hook's `cwd` in `PendingClaudeApproval`.
- **M7** `socket.rs:9884`: after up to 5 min in the queue, `rpc.call("turn/steer").await?` with a stale `expectedTurnId` may fail. If `call` returns Err on a JSON-RPC error, the Codex loop ends. The machine guard uses the same pattern, but with no wait. Ignore the steer error.
- **M8** Unified-exec or yielded Codex commands may send `item/completed` while the process still runs. Unverified. `cargo`, `docker`, `dotnet`, `mvn` and `gradle` are not in `heavy_process_res`, so an early release goes unseen.
- **M9** Not detected: `python - <<EOF` with `import torch` on the next lines, `uvx whisper`, and `-mpytest` (no space). Words-only false positives: `-c "print('import torch')"`, and comments containing "from keras". Low impact.
- **M10** `outside()` records a pid's first-seen time only during a check or snapshot. A long-running process seen for the first time is treated as "still starting", so its estimate is held again. Conservative.
- **M11** Each PPM instance (dev on 8081, prod, the TS server) has its own queue. They see each other's jobs only through the process scan. Fine, but say so in the docs.
- **M12** `may_be_heavy` sends every git or python command through the async gate, which runs `git rev-parse` (≤3 s) for commit and push. This adds latency only. Light answers are unchanged (I checked Bypass, AutoAllow, rule, Smart and UserApproved).

## Fail-open / fail-closed map
| Failure | Behaviour | Verdict |
|---|---|---|
| Free memory unreadable | Floor check skipped, `fits=true`, only the count decides | Open on memory, closed on count. Same as the old gate. OK |
| Process list fails / reader panics | Empty list: only leases count | Open. Acceptable, but log it |
| DB settings read fails | Defaults (scaled floor, limit 1) | Closed, or reverts a user's floor of 0. OK |
| `git` missing | Falls back to the nearest `.git` dir. Worktrees (`.git` is a file) → light | Open. Minor |
| `git rev-parse` hangs | Killed after 3 s → fallback | OK |
| Hook huge / unreadable / not JSON | Read whole then cut / `None` → light / cut JSON → light | Open. M4 |
| Hook FIFO | Blocks a thread forever; CLI waits up to 600 s, then runs the command | Open. M4 |
| Classification panics | Command runs, no lease | Open. M3 |
| CLI hook timeout (600 s) | The 300 s queue limit stays inside it. The approve-write path has an unlimited timeout | OK |
| Mutex poisoned | `lock()` recovers; `InQueue::drop` does not | M1 |

## Areas that look right
- The `Ledger` lock is std, short, and never held across an await. No lock-order issue: `InQueue::drop` and `released` lock and unlock on their own. The `check` future is `Send`.
- The low-memory refusal still names `memory_wait` with the same wording (the old test's strings still pass in `under_the_floor_*`).
- Waiters are served in arrival order. A waiter that is cancelled, or whose sender is dropped, leaves the queue (the `Err` from `changed()` is handled). The 2 h expiry runs on every memory-guard pulse (`mod.rs:77`).
- No slicing panics found: the `$env:` slices, `a[1..]`, `rest[i+1..]` and `short()` all stay on char boundaries.
- `valid_heavy_max_parallel` checks 1..=8 and whole numbers. Settings tier: 1→2 needs a card, 3→1 does not (tested). The tool is wired into `TOOLS`, `call`, `OWN_MCP_TOOLS` and the JSON, like `background_work`. Output is capped at 32 KiB.
- Lease commands are scrubbed (`scrub_command` + vault with the chat's own scope) before shortening. Release lines in the log carry the label, not the command.
- Old classifier: every boolean the old `is_heavy_segment` returned is unchanged. The only new heavy results are Python, model CLIs, runners, and git with a folder. Removed symbols (`decide_heavy_gate`, `GateVerdict`, `LEASE_MS`) have no remaining callers.

## Recommended actions (order)
1. C1 + I1: make `check()` idempotent per `(session, call_id)`, drop leases for calls already finished or discarded, bump the generation or cancel on interrupt.
2. I2: in Bypass, do not hold a lease while a hard-limit card waits.
3. I5: scrub process command lines before they go into any text.
4. I4: narrow the Python name and process patterns, and age out long-lived outside processes.
5. I7: close the floor and limit loosening doors for chats.
6. I3, I6, I8: decide with the user (limit above 1, Codex coverage, room refusal).
7. M1–M7.

## Metrics
- Type coverage / test coverage / lint: not measured (cargo forbidden). Unit tests in the diff cover the `Ledger` decisions, the live gate's wake-on-release and cancel paths, git hook kinds, Python kinds and tiers. **No test** covers the double check (C1), an interrupt while queued (I1), or wrapper double counting (I3).

## Unresolved questions
1. Does the Claude CLI send a `tool_result` for a call whose PreToolUse hook it abandoned on `interrupt`? I1 holds either way, because the admission comes after it.
2. Do Codex unified-exec commands send `item/completed` before the process exits (M8)?
3. Is the immediate "no room" refusal (I8) intended? It changes behaviour for cargo and model jobs.
4. Should `heavy_max_parallel` be visible in Settings → AI Provider? There is no UI field, so the user can change it only through the Assistant card or the raw HTTP route.

**Status:** DONE_WITH_CONCERNS
**Summary:** The queue logic is sound, but leases outlive their calls (same-call double check in Bypass hard-limit cards; interrupts and respawns leave orphan leases), which with the default limit of 1 blocks every heavy job on the machine. There are also double-counted processes, Python false positives, unscrubbed refusal text, and chat-reachable loosening doors.

## Fixes applied (commit 1ee52b563, author of the change, 25/12)

- C1, I2: in Bypass, a call the hard-limit hook stops on a card is no longer gated by the `heavy-gate` hook; the gate runs after the card is approved. A second check of the same `(session, call)` returns at once.
- I1: a result for a call with no lease is remembered (newest 256), so a check still waiting for it leaves the queue without a lease; a CLI restart in the loop (`gate_gen` bump) and a replaced Codex app-server release the session's leases. Interrupts that bump nothing are covered when the CLI sends a result for the abandoned call; otherwise the loop's end releases (open question 1 stays open).
- I3: a lease claims every heavy process of its family first seen since it was given (less 5 s). Trade-off noted in docs/known-gotchas.md.
- I4: Python script names match whole words; model-tool process patterns require the tool to be the program (or the script Python runs).
- I5: process command lines are scrubbed whole (vault scrubber + command scrubber) before they are shortened, in the gate and in the Assistant tool.
- M1, M2, M3, M4: poisoned-lock waiter removal, listening before reading, classifier panic holds the command, hook files read capped and only when regular.

Not changed, for QL:
- I6 (Codex outside Bypass+guard-only): already scheduled for the next round.
- I7: `PUT /api/settings/ai` is the Settings pane's own route (the user's); `ppm ai set memory_block_free_gb 0` and `ppm config set ai.memory_block_free_gb 0` from a chat predate this change.
- I8: "free − held − estimate ≥ floor" was the approved plan; big jobs needing floor + 8 GB is the consequence. Decision for QL/the user.
- M5 to M12: noted, not fixed.