# SDK host (B): group chat, the group router, prompt schedules and the agent proxy as chat turns (ppm/25)

Branch `sdk-host-b-turns` from main `796628c2`. Step 7 left four Claude runs on a CLI of their own, because TS runs them
as chat turns (`docs/design/sdk-host-step7.md`, "Out"): D-a (group member turn), C13 (group router), D-b (prompt
schedule run), D-d (agent proxy). This moves them onto Rust's chat turn, as TS does, and must land before step 9 deletes
the old CLI code. Design only: nothing here is built yet.

Rule for every choice below (PM, review of `366461be`): where TS and Rust differ, do what TS does.

The Codex paths are unchanged: a Codex group member, a Codex prompt schedule and the Codex proxy keep their current
code. Only the Claude runs move.

## What TS does (d9655127)

Every path ends in `ClaudeAgentSdkProvider.sendMessage` (`claude-agent-sdk.ts:1294`). D-a, C13 and D-b go through
`chatService.sendMessage` first (`chat.service.ts:379`); D-d does not.

The common part through `chatService.sendMessage`:

- `fromOrigin` (`chat.service.ts:118`, applied at `:386`) breaks PPM block markers in the message
  (`neutralizeBlockMarkers`) for every origin except `ws`, `telegram`, `session` and `schedule`. So D-a and C13
  (`group-chat`) and D-b (`scheduler`) are neutralised.
- `prepareSend` (`chat.service.ts:526-734`): permission mode from the option, the session's stored mode, or the
  project default. When PPM tools are on, per-session tokens for `ppm-tabs`, `ppm-db`, `ppm-sessions` and `ppm-specs`.
  The shared context, when sharing is on.
- The provider (`:1403-1867`): the account picked for the session (`accountSelector.forSession`, `buildQueryEnv`),
  the user's MCP servers plus PPM's, `settingSources: ["user", "project"]`, `maxTurns` from the option or the config
  (default 1000). Hooks come from `buildToolHooks`:
  - in bypass, the file-write capture and the gated shell hook, plus the hard-limit hook when
    `hard_limits_in_bypass` is set;
  - in any other mode, the catch-all PreToolUse hook, which sends every tool outside `READ_ONLY_TOOLS` to an approval.
- These options take effect only when the message opens a CLI. When the session already has a live stream
  (`existingStream`, `claude-agent-sdk.ts:1330-1344`), the message is pushed into it and the stream keeps the mode,
  model, `maxTurns`, MCP servers and context it was opened with.

Everything the chat socket adds happens only for sessions in its `activeSessions`. That covers Smart approvals and the
waiver they remember (`ws/chat.ts:1194`, `:2411-2438`), remembered rules, the approval card's buffer, broadcast and
notification, and the `chatLifecycle` events (`:1411-1457`). It also covers "Chat completed". These four runs are not
in `activeSessions`. An `approval_request` reaches only the calling loop, and none of the four callers answers it, so a
tool that needs approval waits until Stop, the schedule's timeout, or the proxy's limit and delete ends the run. Nobody
is notified, and no watcher, relay or dispatcher sees the run.

| | D-a member turn | C13 router | D-b prompt schedule | D-d agent proxy |
|---|---|---|---|---|
| Entry | `agent-runner.ts:39` via `group-chat.service.ts:355` | `responder-router.ts:112` | `runScheduleOnce`, `scheduler-runner.ts:36` | `startAgentTurn`, `proxy-agent-turn.ts:199` |
| Door | `chatService.sendMessage` | `chatService.sendMessage` | `chatService.sendMessage` | `provider.createSession` + `provider.sendMessage` (no `prepareSend`) |
| Session | one per member, `[group:<g>] <name>`, made by `ensureSessions` at burst start (below) | one per burst, `[group:<g>] router`, made at burst start; every routing call of the burst in it | `schedule.session_id`, else a new `Schedule: <name>`; a new one past 80% context | a new `[API] <provider>` per request |
| Folder | the group's project | the group's project | the schedule's folder (no project name) | `~/.ppm/proxy-agent-workspace` |
| Mode / model | bypass, `member.model`, `oneMContext: false` | bypass, `claude-haiku-4-5`, `oneMContext: false` | `schedule.permission_mode` (default bypass), config model, `maxTurns` if set | `plan`, the request's model |
| Origin | `group-chat` | `group-chat` | `scheduler` | traced as `proxy` |
| Block markers | neutralised | neutralised | neutralised | left as sent (`proxy-agent-turn.ts:206-207`) |
| PPM MCP | yes | yes | yes | no (user MCP servers only) |
| Ends | Stop checked between events (the abort is not passed down) | at `done`; error → `[]` | timeout → `abortQuery` | 90 s to the first event, 300 s idle; at most 4 at once |
| Afterwards | kept while alive this process; group or member delete archives and deletes it | deleted at the burst's end, not archived | kept; its own `schedule` notification (`scheduler-runner.ts:105-118`) | `abortQuery` + `deleteSession` |
| In the sidebar | yes, in the group's project | while the burst runs | yes (registered folder) | no (the workspace is no project) |

D-a's sessions follow `ensureSessions` (`group-chat.service.ts:163, 272-291`). At the start of every burst, for every
member:

- If its `sessionId` is in `aliveSessions`, it is reused. `aliveSessions` lists the sessions created by this process.
- Otherwise the old session, if any, is archived (`archiveAndDelete`: transcript to `~/.ppm/teams/<g>/transcripts`,
  session deleted). A new session is created, written to the member, and added to `aliveSessions`.
- The leader's session is written to the group (`setGroupLeaderSession`) either way.

So after a restart, and for a new member, the member starts on a new session. Group delete (`archiveAndForget`) and
member removal (`archiveMemberSession`) archive and delete as well.

D-d: `imagePaths` are passed to `sendMessage`, but the Claude provider never reads them (no `imagePaths` in
`claude-agent-sdk.ts`). So Claude gets no images from the proxy.

## Rust today

All four start a CLI of their own:

- **D-a**: `group_chat/engine.rs:390` `member_reply`.
  - The member's session is made the first time it speaks, then resumed for good: there is no alive set, and no
    archive on a restart or a delete.
  - The CLI is spawned with `Connection::spawn` (`provider`, `:472`): the resume or session id, bypass, the member
    model. No account, no hooks, no MCP.
  - Control requests are refused, and no `chat_sessions` row is written.
- **C13**: `engine.rs:352` → `extension_completion_spawned`. A one-shot with no tools, no settings and no session;
  every routing call runs on its own.
- **D-b**: `schedules/run.rs:291` `drive_claude`. Mode and max turns are passed. No model, no account, no hooks, no
  MCP. It already writes the session rows (`session_for`, `:180`).
- **D-d**: `proxy/agent.rs:932/1021` → `spawn_claude_cli`. A raw `-p` in plan mode, with no account and no session.
  The images are staged and never passed on, as in TS.

Rust's chat turn is the chat actor (`chat/socket.rs`). A message submitted to it (`DeliveryChat::submit`) runs
`execute_with_cli` (`:4224`):

- It writes the `chat_sessions` row.
- It takes the mode from the message, the stored mode or the default, and the model from the message or the config.
- It builds the full spawn plan (`claude_spawn::plan`: MCP, hooks, settings) and picks the account
  (`accounts::session_login`).
- It opens the CLI on the SDK host when `ai.claude_sdk_host` is on, and spawns it when off (`:4364-4398`).

`schedules/script/chat.rs` `start_turn` (`:50-152`) already runs a turn there from a server task: subscribe to
`events()`, submit, collect top-level text, end at `done`, and `cancel` on a deadline.

Unlike TS, the actor does everything the TS socket does for every turn. It notifies "Chat completed"
(`on_chat_done_sampled`, `:4088`), and the approval card (`on_approval_shown_with_ticket`, `:4061`). It sends
`Lifecycle::{UserMessage, Stream, TurnEnded, Migrated, McpSignInNeeded}` (`publish_user_message`, `publish_end`,
`:3705-3770`, `:4150-4163`, `:5087`). It runs Smart decisions (`smart_decision_for`), remembered rules (`rule_for`,
`rule_for_limits`, `offer_for*`, `record_answer`) and the hard-limit waiver. Moving the four runs onto it as they are
would therefore add behaviour TS does not have; the next section turns that off.

## The change

Each path submits a message to the chat actor and reads it back the way `start_turn` does: one helper, moved out of
`schedules/script/chat.rs` into `chat/` and shared by all four. This is the actor every browser chat uses, so the
switch applies to it as to any chat turn.

### Turns the chat socket does not see (TS `activeSessions`)

The message carries a server-set origin, `group-chat`, `scheduler` or `proxy`, in a new field (`_internalOrigin`) only
these internal callers write. The WS socket's strip list (`socket.rs:3376`, beside `_origin` and `_traceOrigin`) gains
it, and the HTTP doors drop it the same way. The actor keys on the origin of the **turn**, not of the chat. So a person
who later types into a D-b or D-a chat gets an ordinary turn, as in TS, where that message goes through `ws/chat.ts`.

For such a turn the actor turns off:

- **"Chat completed"** (`on_chat_done_sampled`) and unread counting. D-b keeps its own `schedule` notification, sent by
  the schedule runner as now (TS `scheduler-runner.ts:105-118`).
- **Every `Lifecycle` event of the turn**: `UserMessage`, `Stream`, `TurnEnded`, `Migrated`, `McpSignInNeeded`. So the
  Assistant's watches, the Telegram relay, `chats_attention` and the session-schedule dispatcher do not see these
  runs through events.
- **Live state readers**, which TS never reaches because these sessions are not in `activeSessions`:
  - `chats_attention` skips a card and a running turn whose origin is `group-chat`, `scheduler` or `proxy`.
  - Such a card can be answered only from its own chat. The Assistant's `chat_answer_approval` does not see it and
    refuses it, as do Telegram and the HTTP answer route.
  - The session-schedule dispatcher treats a chat whose running turn has one of these origins as idle and sends. The
    actor queues the schedule's message behind the running turn as a follow-up. This is what TS does: its dispatcher
    finds no entry in `activeSessions`, and the provider pushes the message into the live stream.
- **Smart approvals**: no `smart_decision_for` auto-allow or auto-deny. A tool that would need approval in that mode
  raises a card and waits, as in TS. Smart never approves it.
- **Remembered rules**: no match (`rule_for`, `rule_for_limits`, saved `chat_approval_rules`), no offer (`offer_for*`)
  and no recording. The existing `design_policy` flag already switches off exactly these lookups. The new origin
  joins the same conditions.
- **The hard-limit waiver**: none is matched or remembered.
- **The approval notification** (`on_approval_shown_with_ticket`): not sent.
- **`/api/chat/sessions/running`**: a chat whose running turn has one of these origins is not listed. TS reads only
  `activeSessions`, so group, router, schedule and proxy turns never show as running (wake lock, spinner).
- **`/api/chat/sessions/status`**: unchanged in kind. Rust merges the trace's runs with live state as TS
  `chatSessionStatusSources` does (`chat-global.ts:50-51`), and keeps filtering to registered projects, so
  `__internal__` rows never appear. The live part follows the `running` rule above.

What stays:

- **The card**, stored on the chat (decision (a), agreed). Whoever opens that chat (D-a, D-b in a registered folder)
  sees it and can answer, from that chat only. Nothing announces it. The run otherwise waits as in TS, until Stop, the schedule's timeout or the proxy's limit and
  delete. A delete settles the card as denied.
- **The read-only pass**, as TS's `READ_ONLY_TOOLS`.
- **The mode's hooks**: file-write capture, the gated shell hook, and the hard-limit hook in bypass when
  `hard_limits_in_bypass` is set. That hook's card waits like any other.
- **Account choice**, the session row, history, the trace, the vault scrubber and redactor.
- **PPM's MCP servers and the shared context**, except for D-d.
- **Stop / `cancel`**.

### Per path

- **D-a**: TS's session rules, in place of today's resume-forever.
  - `group_runs` keeps an in-process set of the member sessions it created (TS `aliveSessions`).
  - At the start of every burst, `ensure_sessions` runs for every member:
    - a member whose session is in the set is reused;
    - otherwise its old session, if any, is archived (below). A new `chat_sessions` row is written in the group's
      project (title `[group:<g>] <name>`), stored on the member, and added to the set;
    - the leader's session is written to the group either way.
  - Group delete and member removal archive the same way. Rust does neither today.
  - The archive is TS `archiveAndDelete` (`transcript-archive.ts`), best-effort and never failing the caller:
    - find `<session>.jsonl` under the Claude projects root (`CLAUDE_PROJECTS_DIR`, else the config dir's `projects`);
      none found → nothing is done;
    - copy it to `<ppm home>/teams/<safe group name>/transcripts/<session>.jsonl`, the path `group_chat/transcript.rs`
      already reads. The group name is reduced to one safe segment, as TS `safeSegment`;
    - check the copy exists; only then remove the session through the chat delete;
    - if the copy or the check fails, keep the session and log a warning naming the session and the reason.
  - Each reply opens the member's chat (`open_for_delivery`) and submits the neutralised prompt with
    `{permissionMode: "bypassPermissions", model: member.model, oneMContext: false}` and origin `group-chat`. The text
    and cost come from the turn.
  - Stop sends `cancel` to the running member chat. TS stops at its next event, which closes the CLI; Rust's `cancel`
    ends the turn the same way.
- **C13**: one router chat per burst, made at the burst's start (`[group:<g>] router`, the group's project).
  - Every routing call of the burst is a message in it: `claude-haiku-4-5`, bypass, `oneMContext: false`, origin
    `group-chat`, neutralised.
  - At the burst's end it is deleted through the chat delete, with no archive.
  - An error gives no speakers, as now.
- **D-b**: keep `session_for` and the rotation, and replace `drive_claude` with a submit.
  - The submit carries the neutralised prompt, origin `scheduler`, the schedule's mode, `maxTurns` when set, and no
    model.
  - The schedule's timeout sends `cancel` (TS `abortQuery`).
  - Output, cost and context % come from the turn's events. The `schedule` notification stays where it is.
- **D-d**: a chat in `~/.ppm/proxy-agent-workspace`.
  - The message has mode `plan`, the request's model and origin `proxy`, with the system prompt in front of the prompt
    and the block markers left as sent.
  - It carries no PPM MCP servers and no shared context, since TS skips `prepareSend`.
  - Images are not passed, as in TS. The staging stays as it is.
  - The 90 s and 300 s limits and the cap of 4 stay.
  - Afterwards it stops the turn and deletes the session (TS `abortQuery` + `deleteSession`), which also settles a
    waiting card as denied.
  - Streaming reads the turn's `text` events into the existing SSE writers.

### What the actor needs

These changes are all in `chat/` (`socket.rs`, `claude_spawn`) and the four callers. None touches `claude_host.rs` or
the install, which belong to the step 8 chat.

1. **An opener for a folder that is no registered project** (D-d's workspace, and a schedule whose folder is not
   registered).
   - Shape: a new `OpenPolicy::Folder(path)`, like the Assistant's work dir.
   - What keeps it internal is that only the proxy and schedule code build it. `pub(crate)` alone is not enough. A
     test checks this by searching the crate's sources: `OpenPolicy::Folder` is constructed only in `proxy/agent.rs`
     and `schedules/run.rs`. The WS and HTTP doors parse only `Any`, `Upgrade` and `ExistingProject`.
   - **The reserved project `__internal__`.** Both D-d's rows and the rows of a D-b in an unregistered folder carry it.
     Today such a D-b writes no row at all (`session_for` returns a bare id). The folder itself is kept as the chat's
     cwd.
     - Project registration refuses the name, as it refuses `__assistant__` (`basic/projects.rs:64`).
     - Every door that takes a project name treats it as an unregistered project: the WS upgrade, `/api/project/<name>/chat/*`
       and the session-id routes that resolve a session's project. That means no attach, no message and no card answer.
       TS behaves the same way (`reportUnregisteredProject`, `ws/chat.ts:1114`, and the idle greeting).
     - The block goes in `open_session_inner`, which today checks only that the row's owner matches
       (`socket.rs:3122-3126`). A row whose project is `__internal__`, or a requested project `__internal__`, is refused
       for every policy but `Folder`, with the unregistered-project answer.
     - **Every door that takes a session id** resolves the session's project and answers as for an unregistered
       project when it is `__internal__`, whatever else the row says. Each has a test:
       - `/api/sessions-mcp`: the target of `send_to_session` and `session_status`, and the Assistant's caller policy;
       - session-schedule targets: `?session=`, the CLI's `--session`, the `session_schedule_*` tools;
       - `read_session_turns`, `list_session_turns`, `search_sessions`;
       - `ppm chat … <id>`;
       - `/api/chat/sessions/read`;
       - the deep link `/assistant?session=`.
     - **Every reader of `chat_sessions` by project skips `__internal__`**: the chat list and `ppm chat list`,
       `chats_attention`, search, `work_stats` and the journal, usage and cost per project, and restart news. TS lists
       sessions from project folders, and neither folder is one. A test lists each reader.
     - **Registering the folder later.** Each such row records its folder in `session_metadata.project_path`. When the
       user registers that folder as a project, every `__internal__` row whose `project_path` is that folder moves to
       the new project in the same transaction. So the old `Schedule: …` chats show up there, as they do in TS, whose
       sidebar lists the folder's sessions once it is a project. D-d's rows are deleted after each request, so in
       practice only schedule rows move.
   - D-b's folder is whatever the user set on the schedule through the API, registered or not, as in TS. Nothing here
     checks or limits it beyond what the schedule routes already do.
2. **Per-message options**: `maxTurns` (D-b), `oneMContext: false` (D-a, C13) and "no PPM tools" (D-d: no PPM MCP
   servers, no shared context; the user's own MCP servers still load). These are required changes, not maybes.
   - As in TS's `existingStream`, they and the model apply only when the message opens a CLI.
   - A message to a chat whose CLI is warm goes into that CLI as it is. The case: a person typed into the schedule's
     chat and its CLI is still alive when the schedule fires.
   - These fields are not added to the fingerprint that decides when the CLI is restarted.
3. **The internal origin and its gates** from the section above.
4. **`neutralize_block_markers`** on the prompt before submit for D-a, C13 and D-b (`report_tools.rs:98`, the same
   function the Assistant's chat control uses).

### What users will see change

| | Before (Rust) | After (= TS) |
|---|---|---|
| D-a | Member runs leave no chat row; a member resumes one session for good | Each member is a chat in the group's project sidebar (`[group:…] name`), with PPM's tools, hooks, account choice and user+project settings. After a restart or for a new member, a new session; the old one is archived. Group or member delete archives and removes them |
| C13 | Nothing | A `[group:…] router` chat while a burst runs, deleted at its end |
| D-b | The schedule's chat with a bare CLI run | The same chat, now with PPM's tools, hooks, shared context and account choice; the model is the configured one |
| D-d | Nothing | Nothing in the sidebar, attention or search. The run uses an account and the user's MCP servers. Images still do not reach Claude |
| Cards | None: the CLI's control requests are refused, so a tool needing approval fails at once | Under a mode that asks, a card is stored on the chat and the run waits. No notification, no Smart, no remembered rule. It is answerable only from that chat; attention, the Assistant and Telegram never see it |
| Notifications | None from these runs | None, except D-b's `schedule` notification as now |

### Decisions (PM, review of 366461be)

- **(a) Cards:** kept on the chat, without notification, Smart, remembered rules or waiver. Extended as in "Turns the
  chat socket does not see".
- **(b) Switch:** all four move in both switch positions. The actor already runs a chat on the host when the switch is
  on and on its CLI when off. Step 9 deletes the old spawns.
- **(c) Leftovers:** Rust deletes through its normal delete. The `session_metadata` row a TS delete leaves behind is
  invisible.

### Accepted differences

- **The subprocess's token handling.** The actor releases an idle CLI and renews the account's token around these
  chats as it does for every chat (Rust's token rotation and idle release). TS keeps these runs outside the socket's
  bookkeeping. The run's outcome is the same either way.
- **A tab open on the chat sees the run live.** A tab already showing a D-a member chat or a D-b chat in a registered
  folder sees the turn stream in, because it rides the actor every tab is attached to. In TS such a tab sees nothing
  until it reloads the history.

## Tests

- **Unit tests:**
  - The message each path submits: mode, model, `maxTurns`, `oneMContext`, origin, no-PPM-tools, and markers
    neutralised for D-a, C13 and D-b but not D-d.
  - D-a's `ensure_sessions`: reuse while alive; archive and new session after a "restart" (empty set) and for a new
    member; leader session written; archive on group delete and on member removal.
  - The archive: copied, checked, then removed; a failed copy keeps the session and logs; no JSONL does nothing; an
    unsafe group name stays inside the archive root.
  - The per-burst router chat and its delete.
  - D-d's delete after the turn.
  - `__internal__`:
    - registration refuses it;
    - the WS upgrade, `/api/project/__internal__/chat/*` and the session-id routes refuse attach, send and card
      answer;
    - the list, attention and search never show it, for D-d and for an unregistered D-b;
    - each session-id door above refuses an `__internal__` session (one case per door);
    - each per-project reader above leaves it out;
    - registering an unregistered schedule folder moves its `__internal__` rows to the new project, which then lists
      the old `Schedule: …` chat.
  - `/api/chat/sessions/running` does not list a chat during such a turn, and lists it during a person's turn.
  - The folder opener:
    - `OpenPolicy::Folder` is built only in the proxy and schedule code (source search);
    - a WS message carrying `_internalOrigin` reaches the actor without it.
  - Per origin, against a fake CLI asking for approval in a non-bypass mode:
    - a card is stored on the chat;
    - no Smart auto-answer, no remembered-rule match or offer, no waiver;
    - no approval or "Chat completed" notification;
    - no `Lifecycle` event;
    - `chats_attention` lists neither the card nor the turn;
    - `chat_answer_approval`, Telegram and the HTTP answer route refuse the card.
  - The dispatcher: a session schedule firing during such a turn is sent, and the actor queues it behind the turn.
  - A person's message into the same chat afterwards gets all of these back.
  - A warm CLI takes a schedule message without restarting for `maxTurns` or `oneMContext`.
- **Suites, off and on, timed:** p8-group, p8-schedules, p8-schedule-providers, p15-cli-schedule (own runner), p10-proxy
  (agent paths), plus the chat regressions (p5-chat, basic-chat-send, p15-warm-cli).
  - The fixture CLIs of p8-group, p8-schedules and p10-proxy now receive a chat turn's arguments, frames and control
    requests instead of a bare `-p` run. They may need to answer `initialize` and hooks the way the p5/p15 chat
    fixtures do.
- **A process count, as in step 7:** with the switch on, no Claude CLI for these runs is started by ppm-server itself.
