# PPM in Rust • review before implementation

Build a second local IDE alongside PPM. Keep the React source byte-for-byte and implement the browser’s existing HTTP and WebSocket contract. The first useful daily workflow ends at P6: open a project, edit and search, run a terminal, review Git changes and work with either Claude or Codex. P1 already gives Thăng a scratch URL he can open. Each subsequent gate is independently demonstrable there.

The reference is the local/test tree at b22b8718a85105537545ea20077409a2586a75a9. The [API inventory](docs/api-inventory.md) lists 779 mounted HTTP method/path pairs by family and ten WebSocket upgrade patterns with their message names. This is a source inventory. Browser traffic and differential tests establish runtime coverage. Pin that reference for the first pass and review newer changes explicitly.

## Delivery gates

Estimates are focused engineer-days for one developer, including contract fixtures and the demo. They assume Linux, an empty scratch home and local projects. Later estimates are provisional. Route families below refer to the inventory. A family spanning phases is split by the operation described.

| Phase | Size | Routes and usable result | Acceptance on scratch |
|---|---:|---|---|
| P1. Shell, auth and workspace | 5–8 d | Static wildcard, health, info, auth, projects, project/workspace, bootstrap reads from settings, system, notifications and feature-intros, WS health/global. Create a project entry and restore its workspace. | Copy UI, shared imports, assets and pinned web build inputs into this repo. Compare source hashes. Run first-launch network trace on both servers. Login, add a temp project, reload a deep link, reopen from another browser. Validate startup fan-out, MIME, compressed assets, fallback, auth errors and change pushes. Implement any required bootstrap read before declaring this gate green. |
| P2. Explorer and editor | 7–12 d | fs, project/files, file settings, html-preview; global watch/index events. Import rust/ppm-walk as first crate with its tests and lockfile. Serve Monaco assets. | Open nested dirs, search ignored/unicode paths, edit, rename, upload and download files, compare tree and walk output byte-for-byte. Change a file externally and observe both clients. Test range responses and denied paths. |
| P3. Terminal | 3–5 d | project/shell and project terminal WS. Open shell at explorer cwd, resize and reattach. | Use a disposable PTY, compare control frames and ordered output. Disconnect, reconnect, then close the stale socket. Run terminal-hidden-resize-e2e.mjs. |
| P4. Git | 6–10 d | project/git and projects/git/clone plus git global events. Branches, status, diff, stage, commit, worktrees and stash. | Duplicate a fixture repo including ignored and renamed files, exercise staged vs unstaged hunks, worktree paths and a conflict. Compare porcelain state after each operation and use a local bare repo for fetch/push. |
| P5. Claude chat | 12–20 d | chat, project/chat, project/tags, accounts, approval-rules, tab-tools-mcp, settings/mcp and mcp-auth. Project chat WS, transcript/activity on global. Use the ambient CLI login (null pick, “Default account”). Credential-management writes return HTTP 501 through P6. Single-project tools, history, usage, approval, cancel, replay and resume. | Script CLI fixtures including approval denied/allowed, a hook, MCP tool, dropped socket, repeated send id and CLI death. Verify two tabs see the same pending decision and only one tool runs. Run acceptance with a synthetic CLI home and a loopback Anthropic fixture. Thăng will try his own login after P6. |
| P6. Codex chat | 8–14 d | Same browser chat contract with one ambient Codex CLI login and account reads. Model list, thread start/resume, turn steering, approvals, usage and rollout history. | Replay recorded app-server frames including interleaved threads, retries and a subagent. Reopen after restart, steer during a turn and interrupt it. Repeat P5’s two-device checks against a loopback backend with a synthetic CODEX_HOME. |
| P7. Extensions and language services | 8–15 d | extensions, ext-mcp, lsp, project/lsp, extension and LSP sockets. Git Graph and Monaco diagnostics/completion. | Activate Git Graph, expand a tree, execute a command, open a webview, restart the host during an RPC. Edit a document across a version gap and check full resync and URI translation. |
| P8. Project work and collaboration | 20–35 d | tasks, org, journal, memory, schedules, teams, group-chat and its WS, sessions-collab, sessions-mcp, project/specs, specs-mcp, assistant, assistant-mcp, card-files, ai-resources and remaining notifications. Connect enabled ppm.notify delivery to the notification dispatcher for push, Telegram and ntfy; P7 covers validation, the per-extension budget and disabled delivery. | Demo a task handoff, journal update on second device, one timed run and group reply. Check idempotent writes, ownership and restart recovery. Run journal-e2e.mjs and selected assistant/task e2e. |
| P9. Database and design | 20–35 d | db, db-tools-mcp; project/designs, design-mcp, design-preview, design-shares, design-shots, /s. Query/edit scratch SQLite, preview and share a disposable design. | Compare paging, types, export bytes and rollback after a failed changeset. Check sandbox CSP, guest scope, comments and snapshot restore. Add external drivers in separate fixture-backed slices. |
| P10. Devices and operations | 25–45 d | remote-desktop, android, web-browser and their sockets; preview, tunnel(s), share-host, tailscale, cloud, loopback, speech, vault, proxy, antigravity-accounts, jira, cli, logs, trace, upgrade, debug and remaining system/settings. Own the 31 account credential method/route pairs listed below. Add separate Claude and Codex accounts via OAuth inside ppm-rs, Switch account, and rotation when an account reaches its limit. Never import tokens from ~/.ppm. | Ship by family: browser tab then device viewer, private preview, settings/integrations and diagnostics. Test binary frames, nonce expiry, feature flags, revocation and disconnect cleanup against disposable peers. Verify explicit switching and limit-triggered rotation with separately enrolled test accounts. Exercise service and upgrade operations only in a VM. |

**After P6.** Daily local editing and two chat providers take priority. The extension ABI and LSP each introduce child-process lifecycles. External DB drivers, Android, screen control, tunnels, Telegram, Jira and cloud need separate peers, credentials or devices. Assistant automation needs storage and reliable cross-session messaging. Ship those in later gates. Keep optional capabilities disabled through existing UI-supported settings where available; document unavailable panels where the UI has no switch. A visible control must not report a successful write that did nothing.

## Server and process boundaries

- Tokio and axum handle HTTP, WebSocket upgrades, timers, cancellation and bounded per-client queues on the same listener. Use tower-http for static assets where it matches reference precedence, encodings and headers.
- rusqlite retains SQLite transactions and the reference schema’s constraints. Run connections on blocking workers with serialized migrations and short write transactions. Start with fresh data. Snapshot import gets its own schema/version tests, including local/test migration numbering.
- portable-pty gives the terminal a real controlling PTY and resize support. Keep reconnect buffers and session ownership in Rust. Use notify for project watches and ppm-walk for the listing.
- Spawn Git directly with argument arrays, explicit repo cwd and machine-readable output. This preserves installed Git behavior for credentials, hooks, worktrees and filters. Use serde DTOs with explicit wire names and fixture checks for missing vs null values.
- Bun/Vite remains a build dependency for the copied web UI. Bundle Monaco, worker assets, service worker and precompressed files as in the reference release pipeline. Run the server against those files and check deep-link fallback separately from missing assets/API paths.
- Keep VS Code-compatible JS extensions in a small Bun subprocess. Reuse extension-host-worker.ts, the API shim and handlers around its Worker port. Replace postMessage transport with length-prefixed frames on stdin/stdout carrying the request/response/event envelopes from src/types/extension.ts. Define binary value encoding before converting structured-clone payloads to JSON. Reserve stderr for logs. Rust owns project access, UI sockets, command dispatch and persisted extension state. Tie pending IDs and listeners to one child generation, fail outstanding calls on exit, replay contributions on reconnect and reject late replies. Check the real ext:activate handshake before declaring Git Graph available.

### Claude CLI

The installed @anthropic-ai/claude-agent-sdk 0.3.322 sdk.mjs constructs stream-json input and output arguments with verbose mode. Its stdio permission path adds `--permission-prompt-tool=stdio`. Its control dispatcher handles `can_use_tool`, `hook_callback` and `mcp_message`. Use this exact SDK build and its matching CLI as the first trace fixture. Record binary version, initialization payload, flags and exit behavior using synthetic accounts. The public streaming model also supports follow-ups and interruption. [Streaming input documentation](https://code.claude.com/docs/en/agent-sdk/streaming-vs-single-mode)

Rust starts the CLI in the project cwd with a per-account scratch config directory, piped stdio and the pinned invocation. Send newline-delimited JSON through a single writer, drain stderr independently and parse stdout incrementally. Send the initialization control request with supported hook matchers/callback IDs and SDK-hosted MCP server names. Pass external MCP server definitions through the CLI configuration. Keep stdin open across user turns. Map system, assistant, partial stream, tool and final result records to the existing session timeline; reconcile partial and final content exactly once.

Route an inbound control_request by request_id. For can_use_tool, persist the pending prompt, emit the existing approval card, then return the matching control_response with allow/updated input or deny/reason. A canceled or already-answered prompt cannot execute twice. For hook_callback dispatch the registered callback ID and return the hook-specific output. For mcp_message forward the embedded JSON-RPC to the named in-process MCP adapter and return its response; preserve notifications and request IDs in both directions. Rust owns reference-equivalent token scoping, project boundaries and tool switches. On disconnect retain the CLI turn and replay it; on child death settle pending requests and resume using the recorded provider session ID. Gate support on a fixture round trip for each control kind.

### Codex app-server

Spawn one account-scoped app-server over stdio with explicit CODEX_HOME. Match the reference initialize/initialized negotiation. Maintain separate inbound server-request and outbound RPC ID maps. Start or resume the thread, then start the turn. Map item deltas, tool approvals, user-input requests, completed items, usage and errors to the same browser contract. Track threadId and the turnId from turn/started; steer a running turn with expectedTurnId or queue until turn/completed. Interrupt with both IDs. Keep transient willRetry notices visible and handle terminal errors separately. Preserve rollout version detection and parent/child identity from the first session_meta record. Bound initialization time, drain/redact stderr and fail pending RPCs when the child exits. Match src/providers/codex-app-server/CLAUDE.md with fixtures for its concurrency and history cases. [App-server protocol](https://developers.openai.com/codex/app-server/)

## Differential acceptance

1. Pin two clean reference fixtures in disposable project directories. Start the TS server from a disposable source copy with its own PPM_HOME; use a separate PPM_RS_HOME for Rust. Bind loopback on two free odd ports, 8303 for Rust and 8305 for TS after checking ss -ltn; 8291 is reserved for the user trial. Isolate provider config, HOME/XDG, git config, logs and child processes. Disable scheduled jobs and external integrations in fixtures. Verify database path and listener identity before sending writes. Never exercise the live listener or use live credentials.
2. Initialize each database from equivalent fixtures or independent writable copies of the same offline snapshot. Drive identical requests in order. Match status, envelope, omission/null, headers, MIME, disposition, byte ranges, compression, redirects, streaming boundaries where meaningful and final file/DB state. Map generated IDs and clock values consistently between steps. Preserve ordering, permission outcomes, IDs referenced by later events, and all unrecognized differences in the failure report.
3. For sockets record both directions, text vs binary, causal ordering, close codes, backpressure, reconnect/replay and duplicate submissions. Replace provider models, remote APIs and PTYs with deterministic fixtures where needed. Run the same focused Playwright workflows against each URL with separate browser storage, and retain failed traces. Check first load and reconnect for unexpected requests even if the page appears usable.
4. Read the reference root and subsystem CLAUDE.md before each port, including src/web and tests/e2e. Check freeze-watch is active before cargo, use cargo -j 8, and run heavy steps under systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 --. Run one heavy job at a time without waiting for nesku, accounting for the ~08:05 reboot. Keep all data under PPM_RS_HOME (default ~/.ppm-rs), refuse aliases into the live home and track only child PIDs started by the test. Local commits only.

## Review decisions

1. P1 defaults to fresh data. Is read-only snapshot import required for the P6 daily-use gate, and which tables/history should come across?
2. The daily-use gate assumes Linux and one dedicated test login per provider. Does extension-host Git Graph need to move ahead of Codex for daily use?
3. Pin the installed provider CLI/SDK pair initially. Which additional CLI versions and desktop operating systems require release-blocking compatibility?

Approval of this plan starts P1. The first implementation commit should import the existing ppm-walk crate and its gate fixtures before creating the HTTP server.

## JS islands

| Component | Runtime and boundary | Reason |
|---|---|---|
| VS Code-compatible extension host | Bun child process with framed requests, responses and events over stdio | Extensions load JavaScript and expect the existing VS Code API shim. |
| DOCX preview | On-demand Bun child reads bounded DOCX bytes from stdin and emits Mammoth HTML and messages as JSON. The child inherits the server's resource scope. | The unchanged UI consumes Mammoth's markup and warnings and sanitizes the markup before rendering. |
| Spec detail and list | Rust reads the Markdown and saved state. An on-demand Bun child evaluates the documents from JSON on stdin and returns the view or list summaries. | Create and GET use the same evaluator for phase status, approval checks, tasks, and waves. |
| Chat draft encoding | On-demand Bun process uses the UI’s shared message and voice codecs. Rust owns persistence. | The browser and server must agree on exactly which structured blocks can carry sender provenance. |


## Route coverage gates and final review

At P8 and P10, enumerate every method and route mounted by the pinned TypeScript server in the phase families. Probe each on the isolated Rust listener and commit the route, method, observed status and fixture name in the phase coverage table. A 501 or a missing fixture keeps the gate open. Verify fallback responses and method mismatches before accepting coverage.

As the last acceptance item before final review, repeat the sweep over every pinned TypeScript route across all phases, including WebSocket upgrades and MCP endpoints. Reconcile every row against the integrated Rust build.

## P1–P7 gaps

Measured by [`docs/p1-p7-route-coverage.md`](docs/p1-p7-route-coverage.md) against the pinned TypeScript routes on private ports 8383/8385: 135 method/route pairs return 501 on the Rust listener, plus 15 mounted methods that answer 405 where TypeScript routes them (flagged in the table). Each stays open until a fixture covers it. Credential writes in `accounts` and `codex-accounts` are 501 on purpose through P6 and are listed anyway.

Of the 135 audited 501s, **31 belong to P10 multi-account** and **104 are due now**. Account OAuth is included in P10. MCP authorization flows stay in the immediate group. Six immediate Clawbot pairs are owned by the P8 Telegram helper, leaving 98 other immediate pairs. The 405 findings are tracked separately.

### P1: 9 pairs

- `/api/projects/:name` PATCH, DELETE
- `/api/projects/:name/color` PATCH
- `/api/projects/:name/image` GET, POST, DELETE
- `/api/projects/last-clone-dir` GET
- `/api/projects/reorder` PATCH
- `/api/projects/suggest-dirs` GET

### P5: 68 pairs now

- `/api/approval-rules` GET
- `/api/approval-rules/enabled` PUT
- `/api/chat/sessions/read` POST
- `/api/chat/sessions/status` GET
- `/api/mcp-auth/callback` GET
- `/api/mcp-auth/flows/:id` GET, DELETE
- `/api/mcp-auth/flows/:id/callback` POST
- `/api/mcp-auth/flows/:id/confirm` POST
- `/api/mcp-auth/start` POST
- `/api/mcp-auth/status` GET
- `/api/project/:projectName/chat/pre-compact-messages` GET
- `/api/project/:projectName/chat/prewarm` POST
- `/api/project/:projectName/chat/providers/:providerId/models` GET
- `/api/project/:projectName/chat/search` GET
- `/api/project/:projectName/chat/sessions/:id` PATCH, DELETE
- `/api/project/:projectName/chat/sessions/:id/account` PUT
- `/api/project/:projectName/chat/sessions/:id/archive` PUT
- `/api/project/:projectName/chat/sessions/:id/cancel` POST
- `/api/project/:projectName/chat/sessions/:id/context-usage` GET
- `/api/project/:projectName/chat/sessions/:id/debug` GET
- `/api/project/:projectName/chat/sessions/:id/export.md` GET
- `/api/project/:projectName/chat/sessions/:id/file-changes` POST
- `/api/project/:projectName/chat/sessions/:id/file-changes/answer` POST
- `/api/project/:projectName/chat/sessions/:id/file-changes/diff` GET
- `/api/project/:projectName/chat/sessions/:id/file-changes/revert-turn` POST
- `/api/project/:projectName/chat/sessions/:id/file-changes/reviewed` POST
- `/api/project/:projectName/chat/sessions/:id/file-changes/turns` GET
- `/api/project/:projectName/chat/sessions/:id/file-changes/undo` POST
- `/api/project/:projectName/chat/sessions/:id/fork` POST
- `/api/project/:projectName/chat/sessions/:id/images` GET
- `/api/project/:projectName/chat/sessions/:id/images/strip` POST
- `/api/project/:projectName/chat/sessions/:id/pin` PUT, DELETE
- `/api/project/:projectName/chat/sessions/:id/read` POST
- `/api/project/:projectName/chat/sessions/:id/side-question` POST
- `/api/project/:projectName/chat/sessions/:id/tag` PATCH, DELETE
- `/api/project/:projectName/chat/sessions/:id/tasks` GET
- `/api/project/:projectName/chat/sessions/:id/turn-window` GET
- `/api/project/:projectName/chat/sessions/:id/turns` GET
- `/api/project/:projectName/chat/sessions/:id/turns/:turnId` GET
- `/api/project/:projectName/chat/sessions/:id/unread` POST
- `/api/project/:projectName/chat/sessions/:id/usage` GET
- `/api/project/:projectName/chat/sessions/bulk-tag` PATCH
- `/api/project/:projectName/chat/sessions/running` GET
- `/api/project/:projectName/chat/upload` POST
- `/api/project/:projectName/chat/uploads/:filename` GET, DELETE
- `/api/project/:projectName/tags/:id` PATCH, DELETE
- `/api/project/:projectName/tags/default-tag` PATCH
- `/api/project/:projectName/tags/reset` POST
- `/api/settings/mcp/:name` GET, PUT, DELETE
- `/api/settings/mcp/import` POST
- `/api/settings/mcp/import/preview` GET
- `/api/tab-tools-mcp` GET, HEAD, OPTIONS, PATCH, POST, PUT, DELETE
- `/api/approval-rules/:id` DELETE
- `/api/project/:projectName/chat/slash-items/cache` DELETE

### P10 multi-account: 31 credential pairs transferred from P5 and P6

- `/api/accounts` POST
- `/api/accounts/:id` PATCH, DELETE
- `/api/accounts/:id/limit-reset` POST
- `/api/accounts/:id/test-token` POST
- `/api/accounts/:id/verify` POST
- `/api/accounts/export` POST
- `/api/accounts/import` POST
- `/api/accounts/oauth/callback` GET
- `/api/accounts/oauth/exchange` POST
- `/api/accounts/oauth/refresh/:id` POST
- `/api/accounts/oauth/start` GET
- `/api/accounts/oauth/url` GET
- `/api/accounts/settings` GET, PUT
- `/api/accounts/test-export` POST
- `/api/accounts/test-raw-token` POST
- `/api/codex-accounts/:id` PATCH, DELETE
- `/api/codex-accounts/:id/reset-credit` POST
- `/api/codex-accounts/api-key` POST
- `/api/codex-accounts/browser-login` POST
- `/api/codex-accounts/browser-login/:id/callback` POST
- `/api/codex-accounts/browser-login/:id/status` GET
- `/api/codex-accounts/device-login` POST
- `/api/codex-accounts/device-login/:id/status` GET
- `/api/codex-accounts/export` POST
- `/api/codex-accounts/import` POST
- `/api/codex-accounts/strategy` PUT
- `/api/codex-accounts/browser-login/:id` DELETE
- `/api/codex-accounts/device-login/:id` DELETE


### Shared (settings, system, notifications; phase to be assigned): 27 pairs

- `/api/settings/ai/providers/:id/effort-status` GET
- `/api/settings/ai/providers/:id/models` GET
- `/api/settings/ai/providers/:id/probe` POST
- `/api/settings/ai/providers/antigravity/account` GET
- `/api/settings/ai/providers/status` GET
- `/api/settings/auth/password` PUT
- `/api/settings/clawbot/paired` GET
- `/api/settings/clawbot/telegram` GET, PUT
- `/api/settings/clawbot/telegram/connect` POST, DELETE
- `/api/settings/design/skill` POST
- `/api/settings/themes/:id` PATCH, DELETE
- `/api/system/app-icon/:id` GET
- `/api/system/event-loop` GET
- `/api/system/hardware` GET
- `/api/system/host` GET
- `/api/system/resources` GET
- `/api/system/resources/kill` POST
- `/api/system/resources/process/:pid` GET
- `/api/system/resources/signal` POST
- `/api/system/services` GET
- `/api/system/services/:scope/:unit` GET
- `/api/system/services/:scope/:unit/:action` POST
- `/api/settings/clawbot/paired/:chatId` DELETE
- `/api/settings/query-audit/logs` DELETE (P9 query audit)

### Other P1–P7 gaps

- Chat WebSocket `/ws/project/:project/chat/:id` is refused on Rust for session id `9371` with `providerId=claude`, `codex` and none, where TypeScript upgrades. The cause is not checked; the probe uses a made-up session id, so it may be that Rust opens only a known session.
### Mounted methods returning 405

These 15 additional pairs bring the immediate audit backlog to 119. The basic-routes helper owns 110 pairs. P9 mounts the two query-audit methods. Both still need paired verification on main after integration. The P8 Telegram helper owns seven pairs (six plus one). Each needs a paired fixture through the mounted method.

| Method | Route | Pinned TS probe status | Owner |
|---|---|---:|---|
| POST | `/api/project/:projectName/chat/sessions/:id/messages` | 400 | Basic routes |
| POST | `/api/project/:projectName/tags` | 400 | Basic routes |
| POST | `/api/settings/mcp` | 400 | Basic routes |
| DELETE | `/api/project/:projectName/chat/sessions` | 400 | Basic routes |
| PUT | `/api/settings/clawbot` | 200 | P8 Telegram |
| PUT | `/api/settings/config-key` | 400 | Basic routes |
| PUT | `/api/settings/design` | 400 | Basic routes |
| PUT | `/api/settings/device-name` | 400 | Basic routes |
| PUT | `/api/settings/keybindings` | 200 | Basic routes |
| PUT | `/api/settings/proxy` | 200 | Basic routes |
| PUT | `/api/settings/query-audit` | 200 | P9 query audit |
| PUT | `/api/settings/session-trace` | 200 | Basic routes |
| PUT | `/api/settings/theme` | 400 | Basic routes |
| POST | `/api/settings/themes` | 400 | Basic routes |
| DELETE | `/api/settings/approval-rules` | 400 | Basic routes |
