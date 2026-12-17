# ppm/371 — wake a chat when its background work ends (design)

Branch `feat/ppm371-background-wake` from `ab984afc8` (release/0.28.0-beta.2). Rust server only.

## TL;DR

- Two of the four stalls on 17/12 were **PPM's own bug**, not the AI forgetting. A background task that ends a moment
  *before* the turn's last message makes the Claude CLI open its own follow-up turn right after `result`. PPM has already
  parked the CLI by then, reads that follow-up output as "idle output" and **kills the CLI**. Nothing is said anywhere.
  Log proof: `12:58:00.918Z session=0d7cfe27 warm CLI closed reason=idle_output` and `00:52:23Z session=1c082580 … idle_output`.
- The other two were work PPM cannot see: a `nohup` run on the Mac (c017da2c) and a waiter loop that hung (0d7cfe27 11:13Z).
  Only a "you said you'd continue, nothing is running" wake (mechanism 2) catches those.
- Build now: mechanism 1 (fix the kill, and PPM itself wakes the chat with command, exit code and output tail) and
  the Assistant's read-only `background_work` tool. Mechanism 4 already exists; one gap explained below.
- Mechanisms 2 and 3 are designed here and wait for the manager's OK.

## What happened on 17/12 (evidence)

| Chat, time | What it left | What PPM saw | Why nothing woke it |
|---|---|---|---|
| 0d7cfe27 12:57Z | `bagc95hq2`, 3 e2e scripts, `run_in_background` | Task failed at 12:57:55.723 (0.2 s after start, import path error). The chat's last message was written at 12:57:57.8. The CLI opened its follow-up turn at 12:57:58.18 and sent the API request at 12:57:58.72. | The `task_notification` came while the turn still ran (`ended=false`), so `background_followup_active` was never set (`chat/socket.rs:7312`). At `result`, `live_tasks` was empty, so the CLI was parked (`socket.rs:8112-8127`). Its first stream frame hit `claude_warm.rs:121` → `Idle::Gone("idle_output")` → CLI closed at 12:58:00.918 (log line above). The transcript shows the dangling notification turn and a `<synthetic>` "No response requested." when the next message resumed it at 13:21. |
| 1c082580 00:52Z | Mac test | Same `idle_output` close at 00:52:23.825Z | Same bug. |
| c017da2c 10:53Z | `nohup` chain on the Mac, nothing local | No local process, no task | Nothing local ends. It had a schedule for 11:10; the manager woke it at 11:07. |
| 0d7cfe27 11:13Z | `bhiuwv9lz`, a `while pgrep…` waiter over ssh | The waiter hung (zsh glob error); no notification ever came | Task really still "running". Only a stall wake catches it. |

The 11:53Z gap in 0d7cfe27 was a real 19-minute Mac build and the CLI woke itself at 12:12:38 (works as designed).

Same signature elsewhere that day (not reported): `e50bd7be 02:03:17Z`, `213a63e0 09:48:34Z` (`idle_output`).
`child_alerts/wake_debts.rs:9-11` already names this hole: "a background task that ends inside a running turn is
counted as answered by that turn's end, though the CLI may answer its notification in a turn of its own afterwards".

## Mechanism 1 — background task ends → the chat hears it (BUILD NOW)

### 1a. Stop killing the CLI's own follow-up turn silently

- `chat/claude_warm.rs:116-126` `idle_wait`: a parked CLI that writes turn output (`assistant|user|result|stream_event`)
  is the CLI answering a task notification. Today: `Idle::Gone("idle_output")`. New: `Idle::Followup`, which still
  closes the CLI (no change to the parking design, no un-parking inside the 2,000-line turn loop) but makes the chat
  actor **deliver a PPM wake message** right after.
- `chat/socket.rs:7303-7378`: every terminal `task_notification` (whether `ended` or not) is recorded in `Preview` as a
  `TaskEnd { task_id, status, summary, output_file, command, at }` (command from the shells bar). The list is cleared
  when a turn starts from a message (user, chat, schedule, PPM). So at follow-up time PPM knows exactly which tasks ended.
- `chat/socket.rs:8514-8526` `next_idle_command`: on `Idle::Followup`, close the CLI (`release_warm_claude("idle_output")`)
  and submit a system note (`deliver_system_note`, `socket.rs:4059`, the memory wake's path, `priority: later`).
- Also `chat/socket.rs:6899` (`release_idle` while `background_followup_active`): PPM cuts the CLI's follow-up turn for
  a pick change or the memory guard. Same wake there, so the notification is not lost with the CLI.

Wake text (PPM built-in, English):

```
[PPM] A background task you started ended after your turn closed, and your CLI could not answer it:
- `npm run e2e…` failed (exit code 1), task bagc95hq2, ended 12:57:55Z
  Last lines of C:\…\tasks\bagc95hq2.output:
    waiting-window-e2e.mjs exit 1 in 0s
    code: 'ERR_UNSUPPORTED_ESM_URL_SCHEME'
Read the result and carry on with your work.
```

- Exit code: from the CLI's `summary` ("failed with exit code 1"), status otherwise. Last 12 lines, at most 2 KB,
  ANSI stripped, read with a bounded tail (no full file read). The text goes only into that chat's transcript, never
  into ppm.log.
- Cap: at most 6 such wakes per chat per hour; past it the wake is skipped, logged, and the existing wake debt tells the
  manager (`tasks/child_alerts`).
- `Lifecycle::Woken { by: Background }` is published as today, so a wake no turn answers still reaches the manager.

### 1b. What is NOT built now (later, with reasons)

- A process-tree watcher for processes the AI detaches itself (`Start-Process`, `nohup … &`, `ssh … &`). Findings:
  every chat CLI on Windows is in a Job Object with `KILL_ON_JOB_CLOSE` (`win_proc_tree/mod.rs:22-40`), so detached
  children die with the CLI anyway; Claude's own `run_in_background` already reports exit + output; and Windows/Unix give
  no exit code for a process PPM did not spawn unless a handle is opened before it ends. Worth doing only if the
  stall wake (mechanism 2) proves not enough.
- Codex / Antigravity: Antigravity already has `antigravity/background_watch.rs`; Codex has no background task API.
- PPM restarts (installs) kill CLIs with running tasks: the tasks die. Separate task if wanted.

## Mechanism 4 — memory_wait releases the CLI (EXISTS, one gap)

- Already built in ppm/138: `memory_guard/idle_release.rs:83-87` picks every chat with a memory wait,
  `chat/socket.rs:1703-1764` releases it on the next pulse. 17/12 logs show it working (`reason=memory_wait`,
  20-30 s after the call, many times between 10:40Z and 12:21Z).
- Gap: a chat whose CLI still runs a background task (`running_tasks`, `background_followup_active`, `socket.rs:1727-1731`)
  is skipped, because releasing the CLI kills the task. I will **not** change that (the task is usually what it waits
  for). Instead the new Assistant tool shows "holds its CLI because task X runs".
- Question for the manager: which three chats did Miu see at 12:24Z? The log shows only `a5678dce` released at 12:20:51.
  If they had background tasks, that is the gap above.

## Assistant tool `background_work` (BUILD NOW)

- On `ppm-assistant` (`assistant/system_tools.rs` + `system-tools.json` + `tool_policy.rs` OWN_MCP_TOOLS). Read-only,
  never asks. **Not** in `OWN_TOOLS_WITHOUT_OUTSIDE_TEXT` (`assistant/provenance.rs:86`): commands and output come
  from chats, so it counts as outside text (the stricter protection level).
- Answer (≤ 32 KiB, `SYSTEM_TOOL_MAX_BYTES`), optional `project` / `session_id` filters:
  - per chat: running background tasks (id, command, since), whether its CLI is held and why (`warm`, `background`,
    `followup`), memory wait (GB, since);
  - the last 100 PPM wakes server-wide (time, chat, kind `background`/`memory`/later `stall`/`wait_chain`, detail,
    delivered or skipped and why).
- Card: Assistant tools need only the readable name (CLAUDE.md "Every PPM tool gets a card", exception).

## Mechanism 2 — stall wake (DESIGN ONLY, needs OK)

When a chat's turn ends and the chat is **on duty** but **nothing will wake it**, PPM wakes it after `STALL_WAKE_MIN`.

- On duty: its PPM task is In progress with `workingSessionId` = this chat, **or** the turn's `final_text`
  (`Lifecycle::TurnEnded`, `assistant/telegram/ports.rs:160`) promises to go on: EN/VI patterns such as "I'll continue
  when", "I'll get notified", "once it finishes", "sẽ tiếp tục khi", "khi xong tôi".
- Nothing will wake it: no running background task, no follow-up in flight, no enabled session schedule due within the
  window, no memory wait, no card waiting for the user, nothing queued, not inside `send_to_session wait`.
- Timer: 10 minutes idle (setting `ai.stall_wake_minutes`, 0 = off). Re-checked on the 60 s child-alerts tick
  (`tasks/child_alerts/runner.rs`), new rule file `tasks/child_alerts/stall_wakes.rs` beside `wake_debts.rs`.
- Wake text: "[PPM] You ended your turn at 12:57Z saying «…». Nothing PPM can see will wake you: no background task of
  yours runs and you have no schedule or memory wait. Check that work now. If it still runs, wait for it in the
  foreground (≤ 90 min) or make a session schedule; if it is done or blocked, report to the chat that gave you the work."
- Cap: 2 stall wakes in a row with no other turn in between (user, chat, schedule, task end). Then the manager is told
  once (existing `teller`) and PPM stops.
- Would have cut 0d7cfe27's 24 min to 10, c017da2c's to 10 (if no schedule), and caught the hung waiter.

## Mechanism 3 — wait chains (DESIGN ONLY, needs OK)

- Edge A→B is opened when A's turn ends and one of its last two tool calls was `send_to_session` to B (not `wait: true`),
  and A has nothing else that will wake it. The edge closes when B sends anything to A, or A starts a turn for any reason.
- If B is idle (turn ended, nothing running or queued) for 15 minutes (`ai.wait_chain_minutes`) while the edge is open,
  PPM wakes B once: "[PPM] «A title» (id) messaged you at T and is waiting for your answer. Reply with send_to_session,
  or tell it you can't." and tells A's manager in one line (existing teller, project's manager chat).
- One wake per edge. Excluded: B is the PPM Assistant; B is a Design chat; A→B where B's last answer to A was after A's
  message (already answered).
- `memory_wait` "chains" are already covered: a lasting memory wait is told to the manager by `child_alerts`.

## Risks

| Risk | Guard |
|---|---|
| Wake loops (a wake turn starts a task that ends → wake…) | Each mechanism-1 wake needs a real task end; cap 6/h/chat. Stall wake cap 2 in a row; wait-chain wake 1 per edge. |
| Cost per wake | A wake is one turn that re-reads the chat's context. 0d7cfe27 read ~860k cached tokens per call: inside the 1-hour cache that is ~0.1× input price; after it lapses a cold resume re-writes the whole context (~12× more). Mechanism-1 wakes come seconds after the CLI closed (cache warm). Stall wake at 10 min is also inside the cache window. |
| The CLI had already consumed the notification inline | Then it never opens a follow-up turn, so `idle_output` never fires and no wake is sent. No double answer. |
| A wake that interrupts a user | `priority: later`, behind any running turn, like the memory wake. |
| Secrets in output tails | Only to the chat that owns the task (it would read the file anyway); not logged; the Assistant tool lists commands through the vault turn scrubber like `chat_session_processes` does. |
| Kill-then-resume costs a cold CLI start (~5-10 s) | Acceptable: happened 4 times on 17/12. Un-parking the CLI mid-turn is a much larger change in `execute`. |

## Tests

- `claude_warm.rs`: a parked CLI writing a `stream_event` gives `Idle::Followup`; `prompt_suggestion` still `Idle::Frame`.
- `background_wake.rs` (new, pure): summary → exit code, tail of an output file (bounded, ANSI stripped, CRLF), message
  text, cap per hour.
- socket test with the fake CLI (`chat/socket_*_tests.rs` pattern): task ends before `result`, then the CLI writes a
  follow-up turn → CLI closed and a system note with the command and tail is submitted.
- `background_work` tool: shape, filters, 32 KiB bound; coverage test for the Assistant tool list.
- Plain `cargo build -p ppm-server` on the Mac, then the Windows cross-build.

## Unresolved questions

- Which three chats held ~300 MB in memory_wait at 12:24Z (mechanism 4)?
- Mechanism 2 thresholds: 10 min idle, 2 wakes in a row — OK? Should the phrase match be on by default or only the
  task-In-progress signal?
- Mechanism 3: 15 min, one wake per edge, manager told — OK?
