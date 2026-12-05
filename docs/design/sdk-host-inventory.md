# SDK host inventory (step 0 of `sdk-host.md`)

Status: **doc only**. Every place `ppm-server/src` starts the Claude CLI, speaks its stream-json/control protocol, or
re-implements an SDK reader, with its TS counterpart, the host op it becomes and the TS options it must carry.
Rust: this checkout (base of `design/sdk-host`). TS: `~/Projects/ppm` at **d9655127** (every TS cite read with
`git show d9655127:<path>`). SDK: `@anthropic-ai/claude-agent-sdk` 0.3.322. Abbreviations: `cas.ts` =
`src/providers/claude-agent-sdk.ts`, `qo.ts` = `src/providers/claude-agent-sdk-query-options.ts`, `co.ts` =
`src/providers/claude-complete-once.ts`. Test-only spawns (`claude.rs` tests, `claude_spare.rs:429,439`,
`claude_warm.rs:352`, `chat_session_processes.rs:1710`) are left out.

## Option sets (TS, by name)

| Name | Keys | TS source |
|---|---|---|
| **CHAT** | `executable`?, `pathToClaudeCodeExecutable`?, `sessionId`, `resume`, `forkSession`?, `cwd`, `systemPrompt` (`{type:"preset",preset:"claude_code",append?}`, `qo.ts:163-175`), `settingSources` (`[]` isolated, else `["user","project"]`), `env` (`buildQueryEnv`, `cas.ts:541-620`), `settings:{permissions:{allow:[],deny:[]}}`, `allowedTools`, `disallowedTools`?, `mcpServers`?, `strictMcpConfig`?, `permissionMode`, `allowDangerouslySkipPermissions`, `model`?, `effort`?, `maxTurns`? (0 = omitted), `maxBudgetUsd`?, `thinking`?, `betas`?, `includePartialMessages:true`, `promptSuggestions:true`, `stderr`; at the call site `hooks` (`buildToolHooks`) and `canUseTool`; `extraArgs.worktree` on a new chat's first spawn | `cas.ts:1070-1151`; call `:1879-1896`, `:2008-2015`; worktree `:1899-1901` |
| **ONESHOT** | `executable`?, `pathToClaudeCodeExecutable`?, `cwd` = `<ppm dir>/one-shot`, `model`, `systemPrompt`? (plain string), `effort`?, `thinking:{type:"disabled"}`?, `tools` (`[]` or `["WebSearch"]`), `mcpServers:{}`, `strictMcpConfig:true`, `allowedTools`? (web only), `outputFormat:{type:"json_schema",schema}`?, `settingSources:[]`, `persistSession:false`, `maxTurns` 1/3/12, `env` (`buildQueryEnv(undefined, account)`), `abortController`. `prompt` is a **string**, not a channel | `co.ts:53-79`, `:175-200`; warm variant `claude-one-shot-spare.ts:37-75` (prompt = one-message generator) |
| **MCPCTL** | `executable`?, `pathToClaudeCodeExecutable`?, `cwd`, `settingSources:["user","project"]`, `env` (`buildQueryEnv(cwd, null)`), `settings:{permissions:{allow:[],deny:[]}}`, `mcpServers`? (`resolveMcpServers(cwd)`), `stderr`; prompt = idle channel | `cas.ts:3142-3177` |
| **SLASH** | `cwd`, `executable`?, `pathToClaudeCodeExecutable`?, `settingSources:["user","project"]`, `maxTurns:1`; no `env` (SDK default); prompt = idle generator | `src/services/slash-discovery/sdk-commands.ts:65-74` |
| **PROXY** | `maxTurns:1`, `model` (`sonnet`/`opus`/`haiku`), `env` (= `process.env` + `ANTHROPIC_API_KEY:""`, `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_BASE_URL:""`), `systemPrompt`?, `includePartialMessages:true` (streaming only); no `cwd`, no CLI path | `src/services/proxy-sdk-bridge.ts:57-66,106-108,158-166`; `src/services/proxy-openai-bridge.ts:63-65,125-131` |

## A. Protocol core and chat turns (step 4)

| # | Rust site | What it does | TS counterpart (d9655127) | Host op | Options | Differences |
|---|---|---|---|---|---|---|
| A1 | `claude.rs:321-378` `Connection::spawn_with_env` (`Command::new` `:329`, argv `:341-353`) | Starts `claude -p --verbose --input-format stream-json --output-format stream-json --permission-prompt-tool stdio` + caller args; stderr to null | `startQuery` `cas.ts:164-176` through `query` of `src/providers/claude-cli-process-group.ts` | `query.open` | per caller | SDK builds argv. TS always has a `stderr` callback; Rust drops stderr. Rust env: only `env_remove` of auth keys when a token is set (`:331-334`) |
| A2 | `claude.rs:458-536` `initialize` / `initialize_with` / `initialize_within` | Sends `{"subtype":"initialize",hooks?}`, keeps early frames, times out | Inside SDK `query()`; `initializationResult()` read at `cas.ts:173-174` (MCP config file release) | part of `query.open`; `query.control initializationResult` | — | The 2.1.332 "frames before init" fix and the startup-hook allowance go away (SDK's own) |
| A3 | `claude.rs:203-250` `ControlRouter`/`Controller::request`, `control_cancel_request` `:245` | Out-of-band control requests while the turn loop reads | `Query` methods with `signal` | `query.control <method>` | — | — |
| A4 | `claude.rs:538-560` `Connection::cancel` | SIGTERM (Windows: tree), kill after 3 s | `abortQuery` `cas.ts:3308-3317` (`controller.done()` + `query.close()`) | `query.close` | — | — |
| A5 | `claude.rs:562-575` `Connection::finish` | Close stdin, wait for exit | `closeStreamingSession` `cas.ts:998-1010` | `query.endInput` then `query.close` | — | — |
| A6 | `chat/claude_spawn.rs:105-188` `plan` | Chat argv + MCP accesses | `buildQueryOptions` `cas.ts:1070-1151`, called `:1879-1896` | builds `query.open.options` | CHAT | see D1 |
| A7 | `chat/claude_spawn.rs:11-15` `child_env` + `claude.rs:330-340`; `chat_session_processes.rs:1230` `apply_cli_env` | `PPM_AI_CHAT`, instance/assistant env, `CLAUDE_CODE_ENTRYPOINT=ppm`, token, `CLAUDE_CONFIG_DIR`, session-process env | `buildQueryEnv` `cas.ts:541-620` | `options.env` | CHAT `env` | Rust does not set all four auth keys (`sdk-host.md` §5, blocker 3) |
| A8 | `basic/file_changes/capture.rs:13-29` `hooks` | Hook ids in the initialize request | `buildToolHooks` `qo.ts:299-328`, built `cas.ts:1705-1708` | `options.hooks` (`call kind:"hook"`) | CHAT `hooks` | see D2 |
| A9 | `chat/socket.rs:4214` + `:4345-4348` + `:4387` + `:4409` (`execute`/`execute_with_cli`) | Resolve CLI, plan, spawn, initialize with hooks | `sendMessage` `startQuery` `cas.ts:2008-2015` | `query.open` | CHAT + `hooks` + `canUseTool` | — |
| A10 | `chat/socket.rs:4421-4422` | First `user` frame (`uuid` = turn id) | `firstMsg` `cas.ts:1941-1946`, pushed `:1997` | `query.send` | — | TS frame has `session_id: sessionId`, no `uuid` (`uuid` only on queued pushes, `:927`) |
| A11 | `chat/socket.rs:4897-4898` | Steer push with `priority:"next"` | `pushMessage` `cas.ts:912-937` (`priority` `:925`); existing stream `:1333-1338` | `query.send {priority}` | — | — |
| A12 | `chat/socket.rs:4600-4617` | Retry: drop CLI, respawn with `--resume`, re-initialize | `rebuildQuery` `cas.ts:2037-2051`; crash retries `:2124`, `:2159`, `:2265`, `:2509`, `:2547`, `:2788` | `query.close` + `query.open {resume}` | CHAT with `sessionId:undefined, resume` | — |
| A13 | `chat/socket.rs:4623` | Continue nudge after progress | `buildRetryMsg` `cas.ts:1956-1963` | `query.send` | — | — |
| A14 | `chat/socket.rs:4643`, `:4906` | `interrupt` control request | `sendQueuedNow` `cas.ts:974` | `query.interrupt` | — | — |
| A15 | `chat/socket.rs:4910` (answer read `:4987`) | `background_tasks` | `cas.ts:969` | `query.control backgroundTasks` | — | — |
| A16 | `chat/socket.rs:4651` | User cancel → `conn.cancel()` | `ws/chat.ts:732` → `abortQuery` `cas.ts:3308` | `query.close` | — | — |
| A17 | `chat/socket.rs:5088-5447` | Dispatch of `can_use_tool` and `hook_callback` (`capture-write` `:5090`, `heavy-gate` `:5096`, policy `:5119-5130`, `approve-write`/`hard-limit` `:5196`), else "Unsupported control request" `:5447` | `canUseTool` `cas.ts:1505`; hook functions `cas.ts:1660-1708` | `call` / `reply` frames | — | decisions stay in Rust; only transport changes |
| A18 | `chat/socket.rs:3849`, `:4527`, `:4860` | Late answers: approval reply, bypass gate reply, superseded deny | resolution of the `canUseTool` / hook promise | `reply` frame | — | — |
| A19 | `chat/socket.rs:5565-5577` (park), `:5808-5835` (`take_warm_claude`, `park_warm_claude`) | Keep the CLI between turns, adopt it if the fingerprint matches | TS keeps the live `streamingSessions` entry (`cas.ts:2020`) | host-held `q`; reuse = next `query.send` | — | — |
| A20 | `chat/claude_warm.rs:67-80` `Parked::close`; `:96` `idle_wait` | End a parked CLI; read it while idle | `closeStreamingSession` `cas.ts:998`, `ws/chat.ts:2632` | `query.close`; `ev` frames | — | — |
| A21 | `chat/claude_spare.rs:268-385` `prewarm` (spawn `:368`, init `:371`), `adopt` `:124` | Warm spare for a new chat | `prewarm` `cas.ts:1213-1292` (`startQuery` `:1270`); `WarmSpares.offer` / `adopt` `src/providers/claude-warm-spare.ts:79,140`; adopt call `cas.ts:1986` | `query.open {sessionId}` | CHAT + `sessionId` + `hooks` + `canUseTool` + per-session MCP tokens (`:1273-1286`) | — |
| A22 | `chat/claude_live.rs:14-20` `read_context_usage` (route `basic/chat_reads.rs:367`) | `get_context_usage` | `readContextUsage` `cas.ts:3250-3255` | `query.control getContextUsage` | — | — |
| A23 | `chat/claude_live.rs:23-32` `ask_side_question` (route `basic/chat_misc.rs:265-268`) | `side_question` with cancel on timeout | `askSideQuestion` `cas.ts:3269-3281` | `query.control askSideQuestion` | — | — |
| A24 | `chat/socket.rs:726-733` `claude_controller` | Lookup of the live CLI | `streamingSessions.get` | lookup of `q` | — | — |

## B. MCP sign-in/status and slash commands (step 6)

| # | Rust site | What it does | TS counterpart | Host op | Options | Differences |
|---|---|---|---|---|---|---|
| B1 | `basic/mcp_auth.rs:178-192` `open_control` (spawn `:183`, init `:184`) | Control-only CLI with the dir's MCP servers | `openMcpControlQuery` `cas.ts:3142-3177` | `query.open` (no prompt sent) | MCPCTL | Rust adds `--max-turns 1`, `--no-session-persistence`; no env built (inherits server env); writes its own temp `--mcp-config` (TS: `moveMcpServersToConfigFile`) |
| B2 | `basic/mcp_auth.rs:195-212` `request` | Raw control request; refuses CLI requests | `Query` methods | `query.control` | — | — |
| B3 | `basic/mcp_auth.rs:229-232` `server_states` (probe `:328`) | `mcp_status` | `src/services/mcp-oauth/mcp-status-probe.ts:54`; `mcp-oauth-flows.ts:216` | `query.control mcpServerStatus` | — | — |
| B4 | `basic/mcp_auth.rs:514` (`start_flow` `:506`) | `mcp_authenticate` | `mcp-oauth-flows.ts:100` | `query.control mcpAuthenticate` | — | — |
| B5 | `basic/mcp_auth.rs:597` (`submit_callback` `:586`) | `mcp_oauth_callback_url` | `mcp-oauth-flows.ts:144` | `query.control mcpSubmitOAuthCallbackUrl` | — | — |
| B6 | `basic/mcp_auth.rs:631` (`confirm` `:627`) | `mcp_reconnect` | `mcp-oauth-flows.ts:178`; live chat `cas.ts:3184-3198` | `query.control reconnectMcpServer` | — | — |
| B7 | `basic/mcp_auth.rs:221-227` `close` | `cancel()` the control CLI | `mcp-oauth-flows.ts:234` → `cas.ts:3170-3175` | `query.endInput` + `query.close` | — | — |
| B8 | `chat/slash.rs:16-33` `cli_commands` (spawn `:18`, init `:30`) | Reads `commands` from the initialize answer | `fetchFromSdk` `src/services/slash-discovery/sdk-commands.ts:47-98` | `query.open` + `query.control supportedCommands` + `query.interrupt` + `query.endInput` | SLASH | Rust adds `--no-session-persistence`; TS ends with `interrupt()` + input close, not `close()` |

## C. One-shots (step 7)

All become `query.open` with ONESHOT (cold path `co.ts:175-200`). ONESHOT passes a **string** prompt (see Q2).

| # | Rust site | What it does | TS counterpart | Differences |
|---|---|---|---|---|
| C1 | `claude.rs:618-689` `one_shot_completion` (argv `:634-642`, spawn `:649`) | Generic one-shot; refuses every control request | `claudeCompleteOnce` `co.ts:175-200`, `buildClaudeOneShotOptions` `:53-79` | argv maps 1:1 to ONESHOT (`--tools`, `--strict-mcp-config`, `--setting-sources ""`, `--no-session-persistence`, `--max-turns`, `--system-prompt`, `--thinking=disabled`, `--effort`, `--allowedTools`, `--json-schema`). Rust takes the caller's `cwd`; TS always `<ppm dir>/one-shot`. Rust env = token only |
| C2 | `claude.rs:591-602` `complete_once`, `:604-616` `extension_completion` | Wrappers (`complete_once`: model `"haiku"`, 120000 ms) | `cas.ts:1160-1172` `completeOnce` / `oneShotContext` | — |
| C3 | `claude.rs:577-589` `check` (dev door `main.rs:278-282` `check-claude`) | Spawn, initialize, finish | none (`docs/deviations.md:140`) | becomes `query.open` + `query.control initializationResult` + `query.close` |
| C4 | `git/message.rs:137` (`generate_with_clis` `:57`) | Commit message | `src/services/git-commit-message.service.ts:124-130` (`resolveOneShot` `:49-72`) | Rust: model `"haiku"`, `CliLogin::default()`; TS: `COMMIT_MESSAGE_MODEL` + `pickOneShotAccount` |
| C5 | `journal/summary.rs:51` (`write` `:40`) | Daily summary | `src/services/journal/journal-startup.ts:75` | Rust: `"haiku"`, no `noThinking`, no account; TS: `claude-haiku-4-5`, `noThinking:true` |
| C6 | `logs/issues.rs:376` (`ask_claude` `:366`) | Log triage | `src/services/logs/log-ai.ts:28` | none found |
| C7 | `org/rules/guard.rs:802` (`check_added_lines` `:729`) | Rules check | `askClaudeForRulesCheck` `src/services/org-rules/org-rules-check.ts:68-75` | none found |
| C8 | `org/rules/guard.rs:919` (`check_for_duties` `:878`, caller `org/rules/propose.rs:692`) | Duty check | `checkForDuties` `src/services/org-rules/org-rules-duty-check.ts:50-61` (ask via `askClaudeForRulesCheck`, `:53,:61`) | none found |
| C9 | `smart_approval/judge.rs:198` (`claude_judge_ask` `:182`) | Smart approval judge, `noThinking` | `src/services/smart-approval/approval-judge.ts:133` → `completeOnceWarm` `cas.ts:1182-1205`, `claude-one-shot-spare.ts:37-75` | Rust is always cold; TS keeps one warm one-shot spare |
| C10 | `speech/voice.rs:756` (`ask_claude_haiku` `:736`) | Voice tidy | `src/services/voice-message/voice-haiku.ts:17`, `voiceHaikuCall` `:26-28` | Rust lacks `noThinking:true` |
| C11 | `extensions/host.rs:250` (`run_completion` `:244`) | Extension `ai:complete` | `src/services/extension-ai/extension-ai-complete.service.ts:66` (account `:56`) | Rust `CliLogin::default()`; TS `pickOneShotAccount` |
| C12 | `schedules/script/ctx.rs:233` (`ask_with_cli` `:193`) | Script `ctx.ai.ask` | `src/services/schedule-script/ctx-ask.ts:43-50` | none found |
| C13 | `group_chat/engine.rs:349-353` (`route` `:291`) | Next-speaker router | `src/services/group-chat/responder-router.ts:112` → `backend.sendMessage` (a **chat turn**, bypass, `ROUTER_MODEL`, `oneMContext:false`) | Rust one-shot vs TS chat turn (Q4) |

## D. Other chat-shaped spawners (step 7)

| # | Rust site | What it does | TS counterpart | Host op | Options | Differences |
|---|---|---|---|---|---|---|
| D-a | `group_chat/engine.rs:442-476` `provider` (spawn `:459`, init `:460`) | Member turn: `--session-id`/`--resume`, `bypassPermissions`, `--model`; refuses control requests `:470` | `src/services/group-chat/agent-runner.ts:39-45` → chat `sendMessage` | `query.open` + `query.send` + `query.endInput`/`close` | CHAT (via `sendMessage`) | Rust: no hooks, MCP, settings sources, env build, `canUseTool` |
| D-b | `schedules/run.rs:279-372` `drive_claude` (spawn `:302`, init `:303`, prompt `:343`, refusal `:359`) | Prompt schedule run | `runScheduleOnce` `src/services/scheduler-runner.ts:36-65` → `chatService.sendMessage` `:50-54`; timeout → `abortQuery` `:46` | `query.open` + `query.send`; timeout `query.close` | CHAT (`permissionMode`, `maxTurns`) | as D-a; Rust passes only `--permission-mode`, `--max-turns` |
| D-c | `proxy/agent.rs:285` `forward_via_sdk`, `:342` `forward_openai_via_sdk` → `spawn_claude_cli` `:120-198` (`Command::new` `:131`) | OAuth-account Messages/OpenAI bridge, `max_turns=1` | `forwardViaSdk` `src/services/proxy-sdk-bridge.ts:78-108,158-166`; `forwardOpenAiViaSdk` `src/services/proxy-openai-bridge.ts:41-65,125-131` | `query.open` (string prompt) | PROXY | Rust adds `cwd` = proxy workspace and `--permission-mode plan`; TS sets neither, nor a CLI path |
| D-d | `proxy/agent.rs:832` `forward_agent_messages`, `:921` `forward_agent_chat` (spawn via `:878`, `:906`, `:992`, `:1020`) | Agent proxy turn, no max turns | `startAgentTurn` `src/services/proxy-agent-turn.ts:199-245` (callers `proxy-agent-anthropic-bridge.ts:23`, `proxy-agent-bridge.ts:52`, `proxy-image-bridge.ts:86`) → `provider.sendMessage`, mode `"plan"` (`:29`), cwd `:127-131`, then `abortQuery` + `deleteSession` `:230-235` | `query.open` + `query.send` + `query.close` | CHAT (`permissionMode:"plan"`, `model`?) | Rust: raw `-p`; no session deletion; no hooks/MCP |
| D-e | `chat/usage.rs:66-90` `refresh` (spawn `:71`, `get_usage` `:85-87`) | Rate limits for the CLI's own login | none on the CLI: TS `refreshUsageNow` `src/services/claude-usage.service.ts:373-379` reads over HTTP | unmapped (Q1) | — | — |

## E. SDK-port readers and writers (steps 2–3)

| # | Rust site | What it does | TS counterpart | Host op · step |
|---|---|---|---|---|
| E1 | `chat/claude_messages.rs:1057` `read_session_messages` (all but `compactions_from` `:1071`); caller `chat/history.rs:57-87` `claude_history` (`:69`), reached from `transcript` `:44`, `basic/file_changes.rs:368` | Port of `readSessionMessages` + `getSessionMessages` | `readSessionMessages` `src/providers/claude-transcript-tail.ts:167-180`; `getMessages` `cas.ts:3378-3381` | `session.messages` · 2 |
| E2 | `chat/history.rs:139` (fallback of `claude_full_messages` `:114`) | Falls back to the conversation | `getFullMessages` `cas.ts:3351` | `session.messages` · 2 (the linear parse stays) |
| E3 | `chat/history.rs:377-552` `read_claude_transcript_title` / `_from_file`, helpers `:288-346`; callers `chat/sessions.rs:366`, `basic/chat_fork.rs:142` | Title from transcript head/tail | `getSessionInfoById` `cas.ts:791-800` (`sdkGetSessionInfo` `:793`); `resumeSession` `:683` | `session.info` · 2 |
| E4 | `chat/history.rs:347-375` `open_claude_transcript_safe`; callers `chat/sessions.rs:343`, `:352` | Existence + symlink check before listing | removed by design (§1 "Not a deviations.md row") | none (SDK reads by path) · 2 |
| E5 | `chat/history.rs:556-592` `list_disk_claude_sessions`; callers `chat/sessions.rs:445` (`list_sessions_inner` `:212`), `cli/slice_c/chat_list.rs:58` (`claude_sessions` `:50`) | Disk listing of `<uuid>.jsonl` | `listSessionsByDir` `cas.ts:724-745` (`sdkListSessions` `:737`, `findMissingSessions` `:3445`); `ws/chat.ts:2344`, `:3968`, `:4014` | `session.list` · 2 |
| E6 | `basic/chat_fork.rs:29-97` `fork_prefix`, called `:249-251` (`fork_with_cli` `:206`) | Writes the forked transcript, `custom-title` `:92` | `forkAtMessage` `cas.ts:866-880` | `session.fork` · 3 |
| E7 | `basic/sessions.rs:118-165` `rename` (DB write `:138`) | Stores the title in `session_titles` only | `renameChatSession` `src/services/chat-session-admin.ts:16-21` (`sdkRenameSession` `:20`) | `session.rename` · 3 (new call) |
| E8 | `collab/create.rs:535` | Child chat title, DB only | `nameInProvider` `src/services/session-collab/collab-env.ts:105-116` (`:112`) | `session.rename` · 3 (new call) |

### D1. Chat options: `claude_spawn.rs` argv vs CHAT

- Same: `--include-partial-messages`, `--session-id`/`--resume`, `--permission-mode`, `--model`, `--effort`,
  `--allowedTools`, `--disallowedTools`, `--max-turns` (omitted at 0), `--mcp-config` (one file per PPM server),
  `--strict-mcp-config` + `--setting-sources ""` (Assistant).
- In TS, not in Rust: `settingSources:["user","project"]` for ordinary chats (Rust passes none, so the CLI's
  default sources apply); `settings:{permissions:{allow:[],deny:[]}}`; `allowDangerouslySkipPermissions`;
  `maxBudgetUsd`; `thinking`; `betas`; `promptSuggestions`; `forkSession` (Rust never passes `--fork-session`);
  `extraArgs.worktree`; `strictMcpConfig` for an extension-bound chat (`cas.ts:1890`; Rust only for the Assistant);
  `systemPrompt.append` of the provider's `system_prompt` and the extension CLI hint (`cas.ts:1411-1413`; Rust
  appends only design, Assistant and binding instructions).
- Rust always passes `--model` (falls back to a default); TS only when `buildModelQueryOptions` gives one.

### D2. Hooks: `capture.rs:13-29` vs `buildToolHooks`

- Non-bypass PreToolUse: Rust `capture-write` (file matcher) + `approve-write` (no matcher, no timeout); TS one
  `.*` hook with `PERMISSION_HOOK_TIMEOUT_SECONDS` that chains preToolUse, shell, file write and heavy gate.
- Bypass PreToolUse: both have file write, heavy gate (shell matcher, timeout), optional hard-limit last.
- PostToolUse/PostToolUseFailure: Rust file matcher only; TS `[shell, fileWrite]` (the shell begin/end hook has
  no Rust counterpart).
- `UserPromptSubmit`: TS only (`qo.ts:326`); design step 5.

## Not moved (stays in Rust)

- Policy: `chat/allowed_tools.rs:151` `allowed_tools_for`, `:201` `disallowed_tools_for`; Smart approvals,
  hard limits, remembered approvals; `basic/file_changes/capture.rs:31` `observe`; heavy gate.
- Readers that are PPM code, not SDK code: `basic/jsonl_parse.rs` (also `claude_full_messages`' linear parse,
  `history.rs:114-138`), `chat/claude_messages.rs:1071` `compactions_from`, the turn index `basic/turns.rs`,
  `basic/chat_search.rs`.
- Pool and fingerprint policy: `claude_warm.rs` `SpawnPrint` `:117`, `mismatch_reason` `:148`, `WarmWindow`,
  `credential_cache_ttl_ms` `:211`; `claude_spare.rs` `Spares` (offer/claim/caps).
- Env pieces: `chat_session_processes.rs:1230` `apply_cli_env`, `main.rs:227` `chat_child_env`,
  `claude.rs:299` `strip_claude_child_env` (all feed `options.env`).
- Non-protocol CLI uses: `accounts/claude_accounts.rs:149` `claude auth status` (TS also spawns it directly,
  `src/services/account.service.ts:466-468`); `chat/prepare.rs:73` CLI-on-PATH check; `accounts/claude_usage.rs`
  (HTTP, no spawn).
- Other providers: `codex.rs`, `codex/`, `cursor.rs`, `antigravity/`.

## Questions for review

1. **Usage (D-e).** `chat/usage.rs:66-90` asks the CLI `get_usage` for the no-managed-account case. TS has no
   such call (HTTP only, `claude-usage.service.ts:373`). The SDK has it only as
   `usage_EXPERIMENTAL_MAY_CHANGE_DO_NOT_RELY_ON_THIS_API_YET` (in `sdk.mjs`, not in the §2 allowlist). Should it
   be added to the allowlist, or should Rust follow TS?
2. **String prompts.** ONESHOT and PROXY pass `prompt` as a string. `query.open` in §2 always takes a channel.
   Does `query.open` need a `prompt` string form, or is open + one `send` + `endInput` close enough?
3. **Calls TS makes that Rust does not** (no Rust site): `cancelAsyncMessage` (`cas.ts:943-951`, not in the §2
   allowlist), `stopTask` (`:3298`), `getSettings` for effort status (`:3212`). Steps 4 or later?
4. **Group chat router (C13) and agent proxy (D-d).** TS runs both as chat turns (CHAT options, a persisted
   session; the proxy's is deleted after). Rust runs a one-shot and a raw `-p` spawn. Follow TS here?
5. **Rename (E7, E8).** Rust writes no transcript title today (only `chat_fork.rs:92` writes `custom-title`), so
   step 3 adds a `renameSession` call rather than replacing one.
