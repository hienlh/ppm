# SDK host: step 4 (chat turns)

Branch `sdk-host-step4` from `df63b3c7` (step 3 as approved by review a35c4c05). Plan row: `sdk-host.md` §6, step 4.
Everything new runs only with `ai.claude_sdk_host` on. It is off by default, and with it off a chat turn spawns the
CLI exactly as before. As card 996503c4 asks, each call is the SDK call TS makes, with TS's arguments, and nothing
of ppm-rs's own goes around it.

## Commits

| Commit | What |
|---|---|
| `02fa7e7c` | `turn_bindings` keeps only the ids the session door sends (`session-` prefix, the last 500), as TS. Before, it kept every `clientMessageId` in a ring of 256. |
| `71e3eb87` | Step-8 notes from the step-3 review: no host-script lookup under the working directory; a p15 case for `ppm chat list` through the host. |
| `15ff1be7` | Host: `query.open/send/endInput/interrupt/close/control` (`scripts/sdk-host/queries.ts`). |
| `b4fee570` | ppm-server: the `buildQueryEnv` port, TS's CHAT options, and a chat `Connection` over a host query. |
| `010495d3` | Tests: env over a project's `.env`, a resume after a stuck CLI. The host switch in `run-p15-memguard.sh` and `run-p15-smart-approval-core.sh`. |
| `c076226a` | A `/btw` the caller gave up on is cancelled at the CLI, as TS. `tracked-claude.sh` reads the SDK's `--flag=value`. |

## What was built

- **Host (`scripts/sdk-host/queries.ts`).**
  - `query.open {q, options, hooks?, canUseTool?, stderr?}` is the SDK's `query()` with a streaming input channel. The
    MCP servers go into a 0600 file, never on argv: a port of `moveMcpServersToConfigFile`. The CLI is spawned in a
    group of its own: a port of `spawnCliInOwnGroup`. It answers `{pid}` once the CLI is spawned.
  - `canUseTool` and each hook callback go to Rust as a `call` (`kind: "canUseTool"` / `"hook"`). Rust's reply is
    handed back as TS does it: `{...result, toolUseID}` for `canUseTool`, verbatim for a hook.
  - Other ops:
    - `query.send` pushes a user message.
    - `query.endInput` is `channel.done()`.
    - `query.interrupt` is `q.interrupt()`.
    - `query.close` is `q.close()`. It answers after the CLI exits, and SIGKILLs the group after the grace.
    - `query.control {method, args}` calls one SDK method from an allowlist (`initializationResult`, `getSettings`,
      `getContextUsage`, `askSideQuestion`, the MCP ones, `backgroundTasks`, `stopTask`).
    - `query.abortControl {abortId}` aborts the signal a `query.control askSideQuestion` was given.
- **ppm-server, switch points.**

  | Rust | TS (d9655127) |
  |---|---|
  | `chat/claude_env.rs` `query_env` (new) | `buildQueryEnv`: the server's env, `CLAUDE_CODE_ENTRYPOINT=ppm`, `AI_CHAT_MARK`, `ppmInstanceEnv`, no `EMBEDDED_SEARCH_TOOLS` (and no `RIPGREP_CONFIG_PATH` for the Assistant). The four auth keys are always set. Precedence: settings `api_key` > account > shell > `""`, plus the self-proxy rule. Also `agent_teams`, `CLAUDE_CODE_DISABLE_ARTIFACT` and `CLAUDE_CONFIG_DIR`, then `chatSessionCliEnv` (`cli_env_map`). |
  | `chat/claude_spawn.rs` `host_options` (new) | `buildQueryOptions` for a chat: the CLI path, `sessionId`/`resume`, `cwd`, the preset system prompt with its append parts, `settingSources`, `settings`, `allowedTools`/`disallowedTools`, `mcpServers` in TS's order (the Assistant's own only; an extension-policy chat's extension only; `strictMcpConfig` for both), `permissionMode`, the model with `[1m]`, `effort`, `maxTurns`, `maxBudgetUsd`, `thinking` (`resolveThinkingConfig`), `betas`, `includePartialMessages`, `promptSuggestions` |
  | `claude_host.rs` (new) | The streaming session's query. It turns host events into the CLI's stream-json frames and back, so `socket.rs`, the controller, `claude_live.rs` and the approval code read and write the same frames as before. A Rust `control_request` becomes the SDK method TS calls: `/context` → `getContextUsage`, `/btw` → `askSideQuestion` (abortable), background tasks → `backgroundTasks` (`backgrounded ?? true`), `initialize` → `initializationResult`. |
  | `claude.rs` `Connection` | `Proc::Cli` (the old child) or `Proc::Host` (`HostLink`). `pid`, `cancel` and `finish` work for both. |
  | `chat/socket.rs` spawn and retry, `chat/claude_spare.rs` prewarm | With the switch on, they open the connection through the host (`open_turn_host`, `Connection::open_host`). A retry rebuilds the env and sets `resume` (`respawn_options`). The parked, warm and spare CLIs and a turn adopting one are the same `Connection`, so they work unchanged. |
  | No-overlap rule | `claude_host::open` calls `ensure_session_free(session)` before every `query.open`. A CLI still running that session is SIGKILLed and waited for (≤ 5 s). |

## Differences from TS

- **No per-session thinking budget and no worktree request.** Rust has neither feature, so `thinking` comes from the
  provider config only.
- **No extension CLI hint in `systemPrompt.append`.** Rust has no `extensionCliHint`.
- **Hooks keep Rust's names.** Rust registers its own PreToolUse/PostToolUse/PostToolUseFailure callbacks, each
  answered by the existing Rust code (design §2). TS registers its hooks under its own names.
- **Not mapped in this step:**
  - `get_usage` (step 7 decides it).
  - The MCP control requests (`mcp_status`, `mcp_authenticate`, `mcp_oauth_callback_url`, `mcp_reconnect`) are step 6.
    Until then, with the switch on, they answer `Unsupported control request`.
  - Effort `getSettings` is allowed in the host, but Rust has no effort-status reader to call it.
- **Only `/btw` can be cancelled.** A Rust `control_cancel_request` aborts only the `/btw` question: it is the only
  SDK call TS gives a signal. A cancel that reached the host before its question would find nothing to abort. Rust
  sends it only after the caller has given up, so this does not happen in practice.
- **`check-claude` keeps the old handshake.** It is a dev command (`p5-claude-initialize.py`), and step 9 removes
  that handshake with the rest.
- **The spare is built without the fallback model chain**, as TS's spare is.

## Tests (2026-12-05)

| What | Result |
|---|---|
| `cargo test -p ppm-server` (12G, card e81fcb01, `RUST_MIN_STACK=16777216`) | 2222 passed, 1 ignored, no warnings |
| `ppm-sdk-host` lib / `host_life` / `query_ops` / `session_ops` | 13 / 9 (+1 ignored) / 6 / 5, all pass |
| `p5-claude-initialize.py` | pass (both lines) |
| Suite binary build | `locked-cargo.sh build` at 8G with `LOCKED_CARGO_JOBS=1` and a local, git-excluded `.cargo/config.toml` setting `profile.dev.package.ppm-server` `codegen-units = 256`, `debug = 1`: 1m47s, peak at the 8G limit, not killed |

`query_ops` covers four things:
- a turn whose `canUseTool` and hook go through calls;
- close of a CLI that ignores SIGTERM;
- the env: the CLI keeps the options' empty auth keys over the project's `.env`, and a key the options leave out is
  filled from that `.env`, so the trap is live;
- resume while the old CLI is alive: the old one is SIGKILLed, then the new one resumes.

An aborted `/btw` reaches the CLI as `control_cancel_request`. The host's own env, with a poisoned `$HOME/.env` and
`~/.bunfig.toml`, is step 1's `host_life` test.

On the env test and §5: TS hands the CLI the server's own `ANTHROPIC_API_KEY` when no setting or account supplies
one (`claude-agent-sdk.ts:565`). So the port does too, and only a project's `.env` is kept out. The paired suites
run with `ANTHROPIC_API_KEY=fixture-only-key` in the server's env and reach the fake API with the switch on, which
checks that precedence end to end.

Paired suites against TS, through `ppm-rs-heavy` and `run-on-private-ports.sh` on ports 8423/8425, binary
`~/.cache/ppm-rs-step4-bin/ppm-server` (this branch):

| Suite | switch off | switch on |
|---|---|---|
| p5-chat | pass (19) | pass (19) |
| p6-chat | pass (11) | pass (11) |
| p6-controls | pass (19) | pass (19) |
| p15-warm-cli | pass (23) | pass (23) |
| basic-chat-send | 44 pass | 44 pass |
| basic-chat-status | 42 pass | 42 pass |
| p5-approval | fail, first assertion (cards for a mode) | the same |
| basic-approvals | 54 pass, 6 fail (`GET /api/approval-rules`) | the same 6 |
| p8-allowed-tools | 11 pass | 11 pass |
| p15-smart-approval-core | 34 pass | 34 pass |
| p8-remembered-approvals | pass | pass |
| basic-file-changes | 114 pass | 114 pass |
| basic-provider-file-capture | pass | pass |
| p2-chat-mode | 22 pass | 22 pass |
| p8-shared-context | pass (13) | pass (13) |
| p15-memguard | 36 pass | 36 pass |
| p8-tab-tools | pass | pass |
| p8-spec-mcp | pass (8) | pass (8) |
| p9-db-mcp | pass | pass |
| p9-design-mcp | pass | pass |

- **The two reds predate step 4.** They fail the same way on the step-3 binary (`~/.cache/ppm-rs-step3-bin`).
- **The switch-on run went through the host.** A process watch saw 19 host processes whose parent was ppm-server.
- **Two suites first failed only with the switch on**, both fixed in `c076226a`:
  - p15-warm-cli: a `/btw` the caller gave up on stayed open at the CLI.
  - p8-spec-mcp: the `tracked-claude.sh` shim read only the `--flag value` form, and the SDK passes `--flag=value`.
