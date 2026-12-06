# SDK host (B): group chat, the group router, prompt schedules and the agent proxy as chat turns (ppm/25)

Branch `sdk-host-b-turns` from main `796628c2`. Step 7 left four Claude runs on a CLI of their own, because TS runs them
as chat turns (`docs/design/sdk-host-step7.md`, "Out"): D-a (group member turn), C13 (group router), D-b (prompt
schedule run), D-d (agent proxy). This moves them onto Rust's chat turn, as TS does, and must land before step 9 deletes
the old CLI code. Design only: nothing here is built yet.

## What TS does (d9655127)

Every path ends in `ClaudeAgentSdkProvider.sendMessage` (`claude-agent-sdk.ts:1294`). D-a, C13 and D-b go through
`chatService.sendMessage` first (`chat.service.ts:379`); D-d does not.

The common part through `chatService.sendMessage`:

- `prepareSend` (`chat.service.ts:526-734`): permission mode from the option, the session's stored mode, or the
  project default. When PPM tools are on, per-session tokens for `ppm-tabs`, `ppm-db`, `ppm-sessions` and `ppm-specs`.
  The shared context, when sharing is on.
- The provider (`:1403-1867`): the account picked for the session (`accountSelector.forSession`, `buildQueryEnv`),
  the user's MCP servers plus PPM's, `settingSources: ["user", "project"]`, `maxTurns` from the option or the config
  (default 1000). Hooks come from `buildToolHooks`:
  - in bypass, the file-write capture and the gated shell hook, plus the hard-limit hook when
    `hard_limits_in_bypass` is set;
  - in any other mode, the catch-all PreToolUse hook, which sends every tool outside `READ_ONLY_TOOLS` to an approval.
- An `approval_request` in these runs reaches only the calling loop. None of the four callers answers it, and the
  Smart-approval pipeline and approval notifications handle only runs started over the chat socket
  (`ws/chat.ts:975-977`). A card in these runs therefore waits until a timeout, an abort or a delete ends the run.

| | D-a member turn | C13 router | D-b prompt schedule | D-d agent proxy |
|---|---|---|---|---|
| Entry | `agent-runner.ts:39` via `group-chat.service.ts:355` | `responder-router.ts:112` | `runScheduleOnce`, `scheduler-runner.ts:36` | `startAgentTurn`, `proxy-agent-turn.ts:199` |
| Door | `chatService.sendMessage` | `chatService.sendMessage` | `chatService.sendMessage` | `provider.createSession` + `provider.sendMessage` (no `prepareSend`) |
| Session | one per member, `[group:<g>] <name>`, kept and reused | one per burst, `[group:<g>] router`, every routing call of the burst in it | `schedule.session_id`, else a new `Schedule: <name>`; a new one past 80% context | a new `[API] <provider>` per request |
| Folder | the group's project | the group's project | the schedule's folder (no project name) | `~/.ppm/proxy-agent-workspace` |
| Mode / model | bypass, `member.model`, `oneMContext: false` | bypass, `claude-haiku-4-5`, `oneMContext: false` | `schedule.permission_mode` (default bypass), config model, `maxTurns` if set | `plan`, the request's model |
| Origin | `group-chat` | `group-chat` | `scheduler` | traced as `proxy` |
| PPM MCP | yes | yes | yes | no (user MCP servers only) |
| Ends | Stop checked between events (the abort is not passed down) | at `done`; error → `[]` | timeout → `abortQuery` | 90 s to the first event, 300 s idle; at most 4 at once |
| Afterwards | kept; group delete archives the transcript | `deleteSession` at the burst's end | kept | `abortQuery` + `deleteSession` |
| In the sidebar | yes, in the group's project | while the burst runs | yes | no (the workspace is no project) |

## Rust today

All four start a CLI of their own:

- **D-a**: `group_chat/engine.rs:472` `provider`, `Connection::spawn` with the resume/session id, bypass and the
  member model. No account, no hooks, no MCP. Control requests are refused, and no `chat_sessions` row is written.
- **C13**: `engine.rs:352` → `extension_completion_spawned`. A one-shot with no tools, no settings, no session and
  no persistence; every routing call is on its own.
- **D-b**: `schedules/run.rs:291` `drive_claude`. Mode and max turns are passed, no model, no account, no hooks, no
  MCP. It already writes the session rows (`session_for`, `:180`).
- **D-d**: `proxy/agent.rs:932/1021` → `spawn_claude_cli`. A raw `-p` in plan mode, with no account and no session.
  The images of `forward_agent_chat` are staged but never passed on.

Rust's chat turn is the chat actor (`chat/socket.rs`). A message submitted to it (`DeliveryChat::submit`) runs
`execute_with_cli` (`:4224`): it writes the `chat_sessions` row, takes the mode from the message, the stored mode or the
default, and the model from the message or the config. It builds the full spawn plan (`claude_spawn::plan`: MCP,
hooks, settings), picks the account (`accounts::session_login`), and opens the CLI on the SDK host when
`ai.claude_sdk_host` is on, or spawns it when off (`:4364-4398`). `schedules/script/chat.rs` `start_turn` (`:50-152`)
already runs a turn there from a server task: subscribe to `events()`, submit, collect top-level text, end at `done`,
and `cancel` on a deadline.

## The change

Each path submits a message to the chat actor and reads it back the way `start_turn` does: one helper, moved out of
`schedules/script/chat.rs` into `chat/` and shared by all four. This is the actor every browser chat uses, so the
switch applies to it as to any chat turn.

- **D-a**: write the member's `chat_sessions` row in the group's project (title `[group:<g>] <name>`), open it with
  `open_for_delivery` and submit `{permissionMode: "bypassPermissions", model: member.model, oneMContext: false}` with
  origin `group-chat`. The text and cost come from the turn. Stop sends `cancel` to the running member chat. TS stops at
  its next event, which closes the CLI; Rust's `cancel` ends the turn the same way.
- **C13**: one router chat per burst (`[group:<g>] router`, the group's project), every routing call of the burst a
  message in it, `claude-haiku-4-5`, bypass, `oneMContext: false`. It is deleted at the burst's end through the same
  delete a browser's delete uses. Errors give no speakers, as now.
- **D-b**: keep `session_for` and the rotation, and replace `drive_claude` with a submit (origin `scheduler`, the
  schedule's mode, `maxTurns` when set, no model). The schedule's timeout sends `cancel` (TS `abortQuery`). Output,
  cost and context % come from the turn's events.
- **D-d**: a chat in `~/.ppm/proxy-agent-workspace`, mode `plan`, the request's model, the system prompt in front of
  the prompt, and the images passed as TS's `imagePaths` (Rust drops them today). No PPM MCP servers and no shared
  context, since TS skips `prepareSend`. The 90 s and 300 s limits and the cap of 4 stay. Afterwards it stops the turn
  and deletes the session (TS `abortQuery` + `deleteSession`), which also settles a waiting card as denied. Streaming
  reads the turn's `text` events into the existing SSE writers.

### What the actor needs

These are all in `chat/socket.rs`. None touches `claude_host.rs` or the install, which belong to the step 8 chat.

1. **An opener for a folder that is no registered project.** This covers D-d's workspace and a schedule whose folder
   is not registered: TS runs those, and Rust's internal openers refuse them (`OpenPolicy::ExistingProject`, and
   `api::project_path` fails). This would be a new `OpenPolicy` carrying the folder, like the Assistant's work dir.
2. **A per-message `maxTurns`** (D-b), as TS's `sendMessage` option. The actor reads only the config's today (`:4308`).
3. **A per-message "no PPM tools"** (D-d), as TS's skipped `prepareSend`: no PPM MCP servers, no shared context. The
   user's own MCP servers still load.
4. **`oneMContext: false`** (D-a, C13), if the actor does not already take it.

### What users will see change

| | Before (Rust) | After (= TS) |
|---|---|---|
| D-a | Member runs leave no chat row | Each member is a chat in the group's project sidebar (`[group:…] name`), with PPM's tools, hooks, account choice and user+project settings |
| C13 | Nothing | A `[group:…] router` chat while a burst runs, deleted at its end |
| D-b | The schedule's chat with a bare CLI run | The same chat, now with PPM's tools, hooks, shared context and account choice; the model is the configured one |
| D-d | Nothing | Nothing in the sidebar (the workspace is no project). The run uses an account and the user's MCP servers; images reach Claude |
| Cards | None: the CLI's control requests are refused, so a tool needing approval fails at once | See the decision below |

### Decisions for the PM

1. **Approval cards in these runs.** TS raises them, then nobody answers: the run waits until Stop, the schedule
   timeout or the proxy's limits end it (D-d's delete then denies the card). Rust's actor keeps a pending card on the
   chat. Anyone who opens that chat (D-a, D-b) sees it and can answer, and Rust may send the approval notification
   that TS does not.
   - Proposal: keep the card on the chat as Rust does for every chat (it can only end the wait sooner).
   - Proposal: send no approval notification for the origins `group-chat`, `scheduler` and the proxy, as TS sends
     none.
   - Under bypass (D-a, C13, the default D-b) a card comes only from the hard-limit hook when
     `hard_limits_in_bypass` is set, or from AskUserQuestion.
2. **The switch.** Proposal: move all four in both switch positions. The actor already runs a chat on the host when
   the switch is on and on its CLI when off, so each position behaves like TS. Step 9 deletes the old spawns anyway.
   - The alternative is to keep the old spawns while the switch is off. That keeps today's behaviour for off users
     until step 9, at the cost of two code paths for a while.
3. **Leftovers TS keeps.** TS's `deleteSession` removes the transcript but not the `session_metadata` row, and group
   delete only archives transcripts.
   - Proposal: Rust deletes through its normal delete. The row a TS delete leaves behind is invisible, so this
     changes nothing a user can see.

## Tests

- **Unit tests:** the message each path submits (mode, model, `maxTurns`, origin, no-PPM-tools), the per-burst router
  chat and its delete, D-d's delete after the turn, and the opener for an unregistered folder.
- **Suites, off and on, timed:** p8-group, p8-schedules, p8-schedule-providers, p15-cli-schedule (own runner), p10-proxy
  (agent paths), plus the chat regressions (p5-chat, basic-chat-send, p15-warm-cli).
  - The fixture CLIs of p8-group, p8-schedules and p10-proxy now receive a chat turn's arguments, frames and control
    requests instead of a bare `-p` run. They may need to answer `initialize` and hooks the way the p5/p15 chat
    fixtures do.
- **A process count, as in step 7:** with the switch on, no Claude CLI for these runs is started by ppm-server itself.
