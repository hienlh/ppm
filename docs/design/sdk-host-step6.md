# SDK host: step 6 (MCP sign-in and status, slash commands)

Branch `sdk-host-step6` on main `fe5ff3e5` (step 5 and its fix, as approved by review a35c4c05). Plan row:
`sdk-host.md` §6, step 6. Everything new runs only with `ai.claude_sdk_host` on. With it off, `mcp_auth.rs` and
`slash.rs` spawn the CLI exactly as before.

## Commits

| Commit | What |
|---|---|
| `bab58a38` | Review nits of step 5. The Drop path's `query.close` carries the Stop's grace (it had none, so the host used its 20 s). A later `query.close` on a query already closing brings the group kill forward instead of reusing the first close's grace (`queries.ts`; test in `query_ops.rs`, which fails without the fix). §5: `credential_cache_ttl_ms` is a function of its own, the port of `promptCacheTtlMs`. |
| `00791cf4` | Review of the grace fix. Drop comment says 7 s. `sdk-host-step5.md` says 8 s. §5 swaps the unmeasured exit claim for a measurement (below). |
| `6813ef39` | Step 6. |

## What was built

- **MCP sign-in and status (`basic/mcp_auth.rs`).** `open_control` opens a prompt-less query on the host, as TS
  `openMcpControlQuery` (`claude-agent-sdk.ts:3142`) does. The options are built by `sdk_host::mcp_control_options`:
  - the CLI path;
  - `cwd`;
  - `settingSources: ["user", "project"]`;
  - `buildQueryEnv(cwd, null)` (`query_env` with no account);
  - empty permissions;
  - the MCP servers, when there are any. The host writes them to a file (`moveMcpServersToConfigFile` in
    `queries.ts`, as TS does), so they never reach the CLI's command line.

  It has no hooks and no `canUseTool`. Rust's off path adds `--max-turns 1 --no-session-persistence`; TS passes
  neither, so the host path drops them.

  The four requests `mcp_auth.rs` writes become the SDK calls TS makes (`claude_host::control_op`):

  | Rust writes | SDK call | Rust reads back |
  |---|---|---|
  | `mcp_status` | `mcpServerStatus()` | `{mcpServers}` |
  | `mcp_authenticate` | `mcpAuthenticate(serverName, redirectUri?)` | the answer as is |
  | `mcp_oauth_callback_url` | `mcpSubmitOAuthCallbackUrl(serverName, callbackUrl)` | the answer as is |
  | `mcp_reconnect` | `reconnectMcpServer(serverName)` | `{}` |

  A close is `query.close`, the same as TS `control.close()` (`controller.done()`, `q.close()`).
- **Slash commands (`chat/slash.rs`).** These follow TS `fetchFromSdk` (`sdk-commands.ts:65`): `supportedCommands()`
  on a prompt-less query, then the input ends. The options, from `sdk_host::supported_commands_options`, are:
  - the CLI path;
  - `cwd`;
  - the settings sources;
  - `maxTurns: 1`;
  - no env of PPM's own. TS passes none, so the CLI gets the server's environment through the spawn wrapper
    (`cli_env_map`, the port of `chatSessionCliEnv`).

  No CLI request is named `supportedCommands`, so Rust sends the made-up subtype `supported_commands`, and only to a
  query on the host.
- **`claude_host::Open.hooks_init` is optional.** `None` opens with no hooks and no `canUseTool`. Chats and warm
  spares pass `Some`, as before.
- **Not ported (differences):**
  - TS's slash discovery calls `q.interrupt()` after ending the input. The CLI has no turn to interrupt by then, so
    Rust only ends the input and waits for the exit.
  - TS reconnects a signed-in server inside every live chat (`chat-mcp-sign-in-sync.ts`,
    `provider.reconnectMcpServer(sessionId, …)`). Rust has no equivalent on either path. That is a gap older than this
    switch, outside step 6.

## Measurement: how fast a stopped CLI exits

Asked by the review of the grace fix. The real CLI 2.1.322 was run against a fake API, 5 runs each, in the SDK's
order: input closed, then SIGTERM 2 s later.

| CLI state | Exit after its input closes |
|---|---|
| idle, after a finished turn | 4–14 ms |
| mid-turn (fake API still streaming) | none on the input closing; ~10 ms after the SIGTERM, i.e. ~2.01 s after the close |

So the message after a Stop mid-turn waits about 2 s before its CLI opens. TS does not wait: it opens the new CLI
while the old one is still running.

## Tests

- `cargo test -p ppm-server` (12G): 2248 passed, 0 failed, 1 ignored.
  - `control_op`: each MCP request and `supported_commands`, with its read-back.
  - The two option builders, against TS's keys: no account in the MCP env; the servers only when there are any; the
    server's own env for slash.
  - A prompt-less query through the real host and SDK against the fake CLI:
    - argv has no `--permission-prompt-tool`;
    - `initialize` carries no hooks;
    - each MCP request reaches the CLI as the SDK sends it;
    - `supportedCommands` comes back with the CLI's commands.
- `cargo test -p ppm-sdk-host` (8G): green. The fake CLI now answers the MCP requests and lists one command.
- Paired suites against TS d9655127, binary `6813ef39`, ports 8423/8425. With the switch on, the host ran under the
  server from the first suite (`basic-mcp-auth`, which runs the real CLI against a fake OAuth MCP server); with it
  off, no host ran.

| Suite | off | on |
|---|---|---|
| basic-mcp-auth, p5-mcp, basic-settings-mcp, p8-settings-mcp | pass | pass |
| p5-bookmarks, basic-chat (slash items and cache) | pass | pass |
| the other 23 of step 5's 27 suites (turns, chat, controls, tools, trace, digest, account switch) | pass | pass |
| p5-approval, basic-approvals | fail | the same; red since step 4 |
| p8-assistant-persona (:506) | fail | the same; red since step 4 |
| p2-chat-mode ("raise Smart -> Bypass, allowed card": Rust `fromMode: "acceptEdits"`, TS `"plan"`) | fail | the same, 6/6 reruns. Main `fe5ff3e5` without step 6 fails the same way, off and on. It came in with main's commits after `1a94af19`; step 5's branch did not carry them. |

Slower with the switch on: p8-digest 59 s against 11 s, p10-account-switch 87 s against 49 s, p15-memguard 20 s
against 10 s. Not investigated. A likely cause is the wait for a stopped CLI described above, but that is not
measured in these suites.
