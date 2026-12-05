# SDK host: one Bun process for the Claude Agent SDK

Status: **design, for anh's review. Nothing is implemented.** Branch `design/sdk-host`, base main c2ec5ca7.
TS reference: `~/Projects/ppm` d9655127, `@anthropic-ai/claude-agent-sdk` 0.3.322.

## TL;DR

- ppm-rs starts **one** Bun process per server, the *SDK host* (`app/scripts/sdk-host/main.js`). It loads only
  `@anthropic-ai/claude-agent-sdk` 0.3.322 (pinned exactly, as TS does) and a few PPM TS helpers ported next to it.
- Rust and the host talk over **JSON Lines on the host's stdin/stdout**. The host calls the SDK the way
  `src/providers/claude-agent-sdk.ts` does. Every decision (permissions, Smart approvals, hard limits, accounts,
  options, MCP endpoints, trace) stays in Rust. The host only moves frames and callbacks.
- The host replaces Rust's own Claude protocol code (`claude.rs` handshake/control) and its SDK ports
  (`claude_messages.rs`, the title reader `history.rs:316-552`, `chat_fork.rs`'s fork writer).
- If the host dies, every Claude CLI it started dies with it, much like a TS server restart. Rust ends those turns
  with an error, sweeps leftover CLI groups, and restarts the host with backoff. The next message resumes the
  session as usual.
- **Packaging, recommended:** use the `bun` on PATH, as ppm-rs's extension host already does
  (`extensions/host.rs:25`). The SDK becomes an exact-pinned npm dependency of the main package, as in TS's npm
  package. The fallback is a `bun build --compile` host binary (+~100 MB per platform).
- **Cost:** ~+40 MB RSS (measured: Bun 38 MB bare, 76–79 MB with the SDK imported) and ~70 ms once at host start.
  Each frame costs one extra pipe hop.
- **Plan:** 8 small steps, each behind a switch and checked by paired suites against TS. About 3,000 lines of Rust
  go away at the end.

---

## 1. Scope

### Moves to the host (SDK-backed)

| Today in Rust | Host replaces it with | TS reference |
|---|---|---|
| `claude.rs` `Connection` spawn, `initialize`/`initialize_within` (incl. the 2.1.332 "frames before init" fix), `ControlRouter`/`Controller`, `control_cancel_request` | `query()` + `Query` methods | `claude-agent-sdk.ts:164-176` (`startQuery`), `claude-cli-process-group.ts` |
| Raw `control_request`/`control_response` handling in `chat/socket.rs` (~30 sites: `can_use_tool`, `hook_callback`, `interrupt`, `background_tasks`) | `call`/`reply` frames (§2). The decision code in socket.rs stays, only the transport changes. | `canUseTool`, `buildToolHooks` in `claude-agent-sdk-query-options.ts` |
| `chat/claude_live.rs` (`get_context_usage`, `side_question`) | `query.control` | `claude-agent-sdk.ts:3254`, `:3269-3281` |
| `chat/claude_messages.rs` (all of it but `compactions_from`) | `session.messages` = PPM's `readSessionMessages` + SDK `getSessionMessages` | `claude-transcript-tail.ts:24` |
| `chat/history.rs:316-552` (title reader, disk listing) | `session.list` / `session.info` | `claude-agent-sdk.ts:683`, `:737`, `:793`; `ws/chat.ts:2344/3968/4014` |
| `basic/chat_fork.rs:27-100` (`fork_prefix`) | `session.fork` | `claude-agent-sdk.ts:865-874` |
| Rename via our own `custom-title` write | `session.rename` | `chat-session-admin.ts:20`, `collab-env.ts:112` |
| Other CLI spawners: `chat/slash.rs` (commands), `basic/mcp_auth.rs` (MCP status/reconnect), `chat/usage.rs`, `group_chat/engine.rs`, `schedules/run.rs`, `schedules/script/ctx.rs`, `claude.rs` `complete_once`/`one_shot_completion`, `chat/claude_warm.rs`, `chat/claude_spare.rs` | `query.open` with the options TS builds for the same job | `sdk-commands.ts:65-79`, `mcp-oauth-flows.ts:178/216`, `mcp-status-probe.ts:54`, `claude-complete-once.ts`, `claude-one-shot-spare.ts`, `claude-warm-spare.ts`, `prewarm` (`claude-agent-sdk.ts:1213`) |

To confirm in step 0: `proxy/agent.rs:125` (a raw `-p` stream-json run, `--permission-mode plan`) and
`chat/usage.rs:86` (`get_usage` sent as the *initialize* request). Check what TS uses for each. If it is not the
SDK, leave it in Rust.

### Stays in Rust

- **All policy:** `allowed_tools.rs`, Smart approvals, hard limits, remembered approvals, design policy, heavy-gate,
  file-write capture (`basic/file_changes/capture.rs`). Rust answers the host's callbacks with the same JSON it sends
  the CLI today (`hookSpecificOutput…`, `{behavior, updatedInput}`), so these modules do not change.
- **Building the options:** `chat/claude_spawn.rs` stops producing argv and produces the TS
  `buildQueryOptions` object (`claude-agent-sdk.ts:1069-1131`) instead. The warm/spare fingerprint
  (`spawnFingerprint`) is computed over that object, as in TS.
- Accounts, env (`claude_spawn.rs`, `strip_claude_child_env`), token rotation, the MCP endpoints and their tokens,
  CLI path resolution (`PPM_RS_CLAUDE_CLI` / PATH `claude`, passed as `pathToClaudeCodeExecutable`).
- The chat socket, session trace, turn stop, notifications, the warm/spare *pool policy* (the host only holds the
  `Query`), memory guard, leftover-process slices (`CLAUDE_CODE_SHELL_PREFIX` arrives as env).
- PPM's own transcript readers, which are not SDK code: `basic/jsonl_parse.rs` (`parseJsonlTranscript`), the turn
  index (`session_turns`), `compactions_from` (`readCompactions`), search indexing. They read files by byte range
  and gain nothing from the host.
- Codex, Antigravity and Cursor are untouched.

Why the line is drawn here: the host must be replaceable and restartable at any time. Anything that holds a
decision, a database row or a card lives in Rust. The host holds only `Query` objects and their CLIs.

## 2. Protocol (Rust ↔ host)

**Framing.** One JSON object per line, UTF-8, `\n`-terminated, on the host's stdin (Rust → host) and stdout
(host → Rust). The cap is 64 MiB per frame (same as `extensions/host.rs` `MAX_FRAME`). stderr carries the host's
log lines, which Rust writes to `ppm.log` with a `[sdk-host]` prefix. The host never logs a frame body (bodies
carry tokens). Each side has a single writer task, so frames never interleave.

**Frame kinds.**

```jsonc
// host → Rust, first line after start
{"t":"hello","protocol":1,"sdk":"0.3.322","bun":"1.x.y","pid":1234}
// Rust → host request, host → Rust response
{"t":"req","id":17,"op":"query.open","args":{…}}
{"t":"res","id":17,"ok":true,"result":{…}}          // or "ok":false,"error":{"message":"…","code":"…"}
// host → Rust: stream of one query
{"t":"ev","q":"<queryId>","kind":"message","msg":{…SDKMessage…}}
{"t":"ev","q":"…","kind":"spawned","pid":4321}        // the CLI's pid (and pgid on Unix)
{"t":"ev","q":"…","kind":"stderr","line":"…"}          // only when the query asked for stderr
{"t":"ev","q":"…","kind":"end","error":null}          // iterator finished; error = message if it threw
{"t":"ev","q":"…","kind":"exit","code":0,"signal":null}
// host → Rust callback (the SDK is waiting on it), Rust → host reply
{"t":"call","id":"c-88","q":"…","kind":"canUseTool","tool":"Bash","input":{…},"ctx":{"toolUseID":"…","suggestions":[…]}}
{"t":"call","id":"c-89","q":"…","kind":"hook","name":"approve-write","input":{…hook input…},"toolUseID":"…"}
{"t":"reply","id":"c-88","ok":true,"result":{"behavior":"allow","updatedInput":{…}}}
{"t":"cancel","id":"c-88"}                             // host → Rust: the SDK aborted that call's signal
```

`queryId` is chosen by Rust (a UUID), so events never race the `query.open` response.

**Ops.** Each op maps 1:1 to an SDK call in TS.

| Op | Args → result | SDK call | TS site |
|---|---|---|---|
| `query.open` | `{q, options, hooks, canUseTool:bool, stderr:bool, groupGraceMs}` → `{}` | `query({prompt: channel, options})` through PPM's spawn wrapper | `startQuery` `claude-agent-sdk.ts:164`; `prewarm` `:1270`; `sendMessage` `:1294` |
| `query.send` | `{q, message, priority}` | push onto the streaming-input channel | `createMessageChannel` `:185-225`, `priority` `:1338` |
| `query.endInput` | `{q}` | `controller.done()` | same |
| `query.interrupt` | `{q}` | `q.interrupt()` | `:974` |
| `query.close` | `{q}` | `q.close()` | provider dispose paths |
| `query.control` | `{q, method, args}` → result | allowlisted `Query` method: `initializationResult`, `getSettings`, `getContextUsage`, `askSideQuestion`, `supportedCommands`, `mcpServerStatus`, `reconnectMcpServer`, `backgroundTasks`, `stopTask` | `:173`, `:3212-3213`, `:3255`, `:3281`, `sdk-commands.ts:79`, `:3193`, `:3188`, `:969`, `:3298` |
| `session.messages` | `{dir, sessionId}` → `{messages, tailStart}` | `readSessionMessages` (PPM, port of `claude-transcript-tail.ts`) → `getSessionMessages` with a `sessionStore` | `claude-transcript-tail.ts:24` |
| `session.list` | `{dir, limit, offset}` → `SDKSessionInfo[]` | `listSessions` | `:737`, `ws/chat.ts:2344` |
| `session.info` | `{dir, sessionId}` → info or null | `getSessionInfo` | `:683`, `:793` |
| `session.fork` | `{dir, sessionId, upToMessageId?, title?}` → `{sessionId}` | `forkSession` | `:865-874` |
| `session.rename` | `{dir, sessionId, title}` | `renameSession` | `chat-session-admin.ts:20` |
| `host.ping` | → `{rss, heapUsed, queries}` | none | none |
| `host.shutdown` | `{graceMs}` | close every query, then exit 0 | none |

**`options` is the TS object, as JSON**, built in Rust exactly as `buildQueryOptions` builds it:
`pathToClaudeCodeExecutable`, `executable`, `sessionId`/`resume`, `forkSession`, `cwd`, `systemPrompt`,
`settingSources` (`[]` when isolated, else `["user","project"]`), `env` (**complete**: the host never falls back
to its own `process.env`), `settings`, `allowedTools`, `disallowedTools`, `mcpServers`, `strictMcpConfig`,
`permissionMode`, `allowDangerouslySkipPermissions`, `model`, `effort`, `maxTurns`, `maxBudgetUsd`, `thinking`,
`betas`, `includePartialMessages`, `promptSuggestions`. One-shot options follow `claude-complete-once.ts`.
Functions cannot cross a pipe, so three keys are replaced:

- `hooks` = `{"PreToolUse":[{"matcher":"Write|Edit|…","callbacks":["capture-write"],"timeout":N}], …}`. The host
  builds one function per callback name. Each function sends a `call` frame with `kind:"hook"` and returns Rust's
  reply verbatim. These are the same names Rust registers today (`capture.rs:13`: `capture-write`, `heavy-gate`,
  `approve-write`, `hard-limit`; plus `UserPromptSubmit` as in TS `buildToolHooks`).
- `canUseTool: true` → a function that sends `kind:"canUseTool"` and returns the reply. It wires the SDK's
  `signal` to a `cancel` frame.
- `stderr: true` → `stderr` events. The spawn is always the PPM wrapper (§5), never the SDK's default.

**MCP config never reaches argv.** Rust sends `mcpServers` inside the `query.open` frame (a pipe, not argv). The
host does what `moveMcpServersToConfigFile` does: it writes `<ppm dir>/claude-mcp-config/<uuid>.json` (0600, in a
0700 folder), passes the path, and deletes the file once `initializationResult()` settles, or after 10 minutes.
Rust's `Access::path()` files are merged into that one object.

**Ordering rules.**
- Callbacks are separate frames, so an approval reaches Rust's select loop immediately. The TS trap "an approval
  must wake the turn's loop" (`claude-approval-queue.ts`) cannot occur. Rust must still read `call` frames in the
  same select as `ev` frames and never block one on the other.
- The host never times out a callback. The hook `timeout` is the CLI's (`PERMISSION_HOOK_TIMEOUT_SECONDS`).
- When the SDK's iterator throws after a `result` with an error (`Claude Code returned an error result: …`), the
  host sends `end` with `error`, and Rust shows nothing twice (`claude-session-missing.ts` rule).
- "No conversation found" stays a Rust decision (do not resume again), as in TS.

## 3. Lifecycle

- **Start.** Rust starts the host when the server starts, in the background (70 ms import, measured), so the first
  chat does not wait. It is started with: `cwd = <ppm dir>/sdk-host/` (empty, owned by PPM, so no project `.env`
  or `bunfig.toml` is read); `env_clear()` plus only `PATH`, `HOME`/`USERPROFILE`, `SystemRoot`/`TEMP` on
  Windows, `LANG`, and `PPM_RS_HOME`; and stdin/stdout piped. Rust waits for `hello` and checks `protocol == 1`
  and `sdk == "0.3.322"`. Any other answer is a start failure.
- **Health.** `host.ping` every 10 s. Three misses in a row (5 s each) count as a hang: Rust kills the host and
  restarts it. `ping` also reports RSS. If RSS stays over 1.5 GB for 3 pings while no query is live, Rust recycles
  the host quietly.
- **Host death (crash, hang kill, OOM).**
  1. Rust learns of it from the process exit, not only from stdout EOF (see the Windows note in §5).
  2. Every open query ends. Rust emits the turn's error ("Claude host stopped, exit N; this turn was cut"), the
     `turn_stop`, and `done`, withdraws pending approval cards, and empties the warm/spare pools. In-flight
     `session.*` reads are retried once after the restart (they are idempotent). `session.fork` is not retried.
  3. Rust sweeps the CLIs: it SIGTERMs each recorded `spawned` pid's group, then SIGKILLs after 20 s (Rust's copy
     of `endProcessGroup`). On Windows it kills by lineage from the recorded pids.
  4. Restart with backoff 0.5, 1, 2, 4 … up to 30 s, reset after 60 s healthy. After 5 crashes in 2 minutes Rust
     stops and every Claude chat answers "Claude is unavailable: the SDK host keeps failing" plus the last stderr
     lines. Codex and the other providers keep working.
  5. The next message to a cut chat resumes the session (`resume: <id>`), exactly as after a TS restart.
     Restart-news lists the cut chats.
- **Rust dies.** On Linux the host gets `PR_SET_PDEATHSIG(SIGTERM)` (set in `pre_exec`). On every OS the host
  exits on stdin EOF. On macOS, which has no pdeathsig, it also checks `getppid() == 1` every 2 s. Before exiting
  it closes every query, so the CLIs get SIGTERM in their groups.
- **Server shutdown, upgrade or self-replace.** Rust sends `host.shutdown {graceMs: 5000}` and the host closes
  every query and waits for its groups. Rust waits up to 6 s and then kills.

## 4. Packaging

**Facts.** The ppm-rs npm packages (`scripts/npm-packages.ts`) ship no Bun. But ppm-rs already **needs `bun` on
PATH**: the extension host is `Command::new("bun")` on `app/scripts/extension-host/main.js`
(`extensions/host.rs:25`), and the systemd unit puts `~/.bun/bin` first (`docs/cutover.md:42`). Without Bun,
Git Graph and extensions fail today. With this change, Claude chats would fail too.

How TS ships, for comparison: the npm package runs `src/index.ts` with Bun (`bin: src/index.ts`), so npm installs
the SDK **and** its platform package, which carries the native `claude` CLI. The binary archives
(`scripts/release.sh`) compile the SDK into the binary and copy the platform `claude` into `cli/`
(`release.sh:316-334`).

Measured sizes (linux-x64): Bun 1.3.11 runtime 99 MB; SDK package 5.0 MB (`sdk.mjs` 1.38 MB); SDK platform
package 327 MB (the `claude` binary). Windows and macOS were not measured here; step 7 measures them.

| Option | Linux / macOS / Windows | Size per platform package | Notes |
|---|---|---|---|
| **A. Compile the host** (`bun build --compile --target bun-<os>-<arch>`) | all, cross-compiled from Linux | +~100 MB (runtime + bundle) | No Bun needed. The SDK is bundled into our binary, which is the same redistribution as TS's archives. Must be built with Bun ≥ 1.4.4 for Windows (`release.sh:133-137`: older Bun leaks helper threads on Windows). The dotenv autoload of compiled binaries must be turned off (to verify on the pinned Bun). |
| **B. Ship a Bun runtime** next to the binary + host `.js` | all | +~100 MB | Like A, but two files; nothing gained over A. |
| **C. Use `bun` on PATH** (as the extension host does) + host `.js` in `app/` | all where Bun is installed | +~0 (host script ~50 KB). The SDK comes from npm as a dependency of the main package, pinned to exactly `0.3.322`. npm also installs the SDK's optional platform CLI (~320 MB), as TS's npm package does. | No new requirement: Bun is already needed. The host is bundled with `--external @anthropic-ai/claude-agent-sdk` and resolves it from `node_modules` up the tree (the main package's or the hoisted global one); Rust can also pass `PPM_SDK_DIR`. The cutover folder already carries `node_modules/` and a `package.json` that pins the SDK (`docs/cutover.md:62`). |

**Proposal: C now, with a Bun version floor.** The host refuses to start on Bun < 1.3.11 on Linux/macOS or
< 1.4.4 on Windows, and the chat says why. A is the documented fallback if anh wants installs that need no Bun;
it is a packaging change only, and the protocol is the same. In both cases the CLI that runs is still the one Rust
resolves today (PATH `claude` / `PPM_RS_CLAUDE_CLI`), passed as `pathToClaudeCodeExecutable`. That is what TS's
compiled build does, so the SDK's bundled CLI is not used.

## 5. RAM, latency, security, Windows

- **RAM.** Bun with the SDK imported is 76–79 MB RSS against 38 MB bare (Bun 1.3.11, measured 3×). Each live query
  adds the SDK's buffers, expected to be small; step 1 measures it with 10 warm queries. A `session.messages` read
  of a large transcript without a usable boundary can push the host's heap up for a while. That is why
  `readSessionMessages` (tail read) must be the only path to `getSessionMessages` (TS gotcha: the whole-file read
  cost 5.7 GB once), and why the RSS recycle exists (§3).
- **Latency.** One extra hop per frame, plus a JSON parse and stringify on each side: tens of µs for an ordinary
  frame, roughly 1–3 ms per MB for a big tool result (estimate; step 1 measures p50/p99 on `p5-chat`). CLI boot
  (~1.4 s) is unchanged and still dominates a cold turn. Host start is paid once per server, not per chat.
- **Event loop.** A long `session.messages` or `session.list` blocks the host's loop and delays live streams, as
  it blocked the whole TS server. Mitigation: run `session.*` ops in one Bun Worker inside the host (step 4). The
  question of a second host process is in §7.
- **Secrets.** Tokens and MCP tokens never appear on any argv: options travel on the pipe and MCP servers go into a
  0600 file (§2). The host logs op names and ids only. The CLI's env still carries `CLAUDE_CODE_OAUTH_TOKEN`, as in
  TS and ppm-rs today (readable only by the same user).
- **Env poisoning.** (1) Bun itself loads `.env`/`bunfig.toml` from its cwd. The host's cwd is PPM's empty folder,
  and dotenv autoload is turned off (flag to verify on the pinned Bun). The test: start the host with a poisoned
  `.env` in its cwd and in `$HOME`, and assert `ANTHROPIC_*` is absent. (2) The CLI's own project-`.env` problem
  (`docs/lessons-learned.md` ".env poisoning via project cwd") is handled by the `env` Rust builds today. The host
  passes it untouched and never merges `process.env` in.
- **PATH.** Rust passes the env and the CLI path explicitly, so the host's PATH matters only for finding `node`
  when `executable: "node"` is set (a `.js` CLI on Windows, `needsNodeInterpreter`).
- **Process groups (Unix).** The host's spawn is a port of `claude-cli-process-group.ts`: `detached: true`, then on
  exit SIGTERM the group and SIGKILL it 20 s later. It reports `spawned` with the pid so Rust's spawn tracker,
  memory guard, idle release and leftover sweep keep working. Rust keeps a copy of the group sweep for when the
  host itself is gone (§3).
- **Windows.**
  - The host runs in a Job object with `KILL_ON_JOB_CLOSE`, so the host and its CLIs end with Rust.
  - **Handle inheritance:** Bun's spawn inherits every inheritable handle, *including the host's own stdin/stdout
    pipes to Rust*. A CLI would then keep the pipe open after the host dies, and Rust would never see EOF. So the
    host clears `HANDLE_FLAG_INHERIT` on its std handles at start, and on everything else before each spawn (port of
    `windows-socket-inheritance.ts`, via `bun:ffi`). Rust detects host death by process exit anyway.
  - The host opens no sockets (PPM's MCP servers are HTTP, reached by the CLI), so the socket half of that TS
    gotcha does not apply.
  - No process groups: Rust kills by lineage from the `spawned` pids (`descendantsByLineage` rule: child no older
    than parent).
  - Bun ≥ 1.4.4 is required on Windows.

## 6. Plan (small steps, each behind `ai.claude_sdk_host` until step 8)

Every step is checked with paired suites against TS d9655127, run through `ppm-rs-heavy`.

| # | Step | Proof | Rust removed after |
|---|---|---|---|
| 0 | Inventory: confirm each Rust spawner's TS counterpart (incl. `proxy/agent.rs`, `chat/usage.rs`), fix the op list. Doc only. | Review | — |
| 1 | Host skeleton (`scripts/sdk-host/`): hello, ping, shutdown, Worker for `session.*`. Rust `sdk_host` module: spawn, framing, health, restart, crash loop, Windows Job + inheritance. | Unit tests with a fake host; a new `p16-sdk-host-life.mjs` (kill -9 the host mid-turn → turn error, restart, resume); poisoned `.env` test; RSS/latency numbers recorded | — |
| 2 | `session.messages`, `session.info`, `session.list` behind the switch | `basic-big-transcripts`, `basic-chat-reads`, `basic-chat`, `basic-chat-search`, `basic-turns`, `p15-cli-chat`; plus a corpus diff of `/messages` and titles over `~/.claude/projects` (read-only copies): old Rust vs host | `claude_messages.rs` (except `compactions_from`), `history.rs:316-552` |
| 3 | `session.fork`, `session.rename` | `basic-chat-fork`, `p15-cli-chat` (rename; deviation `docs/deviations.md:128` is re-checked) | `chat_fork.rs` `fork_prefix` |
| 4 | Chat turns: `query.open/send/endInput/interrupt/close`, callbacks; `claude_spawn.rs` builds options | `p5-claude-initialize.py`, `p5-chat`, `p6-chat`, `p6-controls`, `basic-chat-send`, `basic-chat-status`, `p5-approval`, `basic-approvals`, `p8-allowed-tools`, `p15-smart-approval-core`, `p8-remembered-approvals`, `basic-file-changes`, `basic-provider-file-capture`, `p2-chat-mode`, `p8-shared-context`, `p15-memguard` | `Connection` chat path; the control plumbing in `socket.rs` |
| 5 | Warm and spare CLIs, `/context`, `/btw`, background tasks, MCP status/reconnect, slash commands, effort `getSettings` | `p15-warm-cli`, `p6-controls`, `basic-mcp-auth`, `p5-mcp`, `p8-tab-tools`, `p8-spec-mcp`, `p9-db-mcp`, `p9-design-mcp` | `claude_live.rs`, the Controller, `slash.rs`/`mcp_auth.rs` spawns |
| 6 | One-shots and the rest: `complete_once`, Smart judge, journal, git message, group chat, schedules (+ script `ctx.ai`), usage, proxy if TS uses the SDK | `p15-smart-judge`, `p8-journal`, `p8-group`, `p8-schedules`, `p8-schedule-providers`, `p15-cli-schedule`, `basic-usage-claude`, `p10-proxy` | `claude.rs` `complete_once`/`one_shot_completion`/`check` |
| 7 | Packaging: host in `app/`, the SDK as a pinned dependency of the main npm package, Bun floor check; measure sizes on all 5 platforms; Windows VM run | `npm-packages.ts --dry-run`; install test from the packed tarball; Windows run of steps 1, 4 and 5 | — |
| 8 | Flip the switch on, delete the old paths, update `docs/deviations.md` | Full gate | the rest of `claude.rs` protocol code, the old switch |

Removed in total: ~700 lines of `claude.rs` protocol/handshake code (and its tests), `claude_messages.rs` +
tests (~1,400), ~240 lines of `history.rs`, ~75 of `chat_fork.rs`, the CLI handshake fix from c2ec5ca7, and the
`control_*` plumbing in `socket.rs`. It also ends the "SDK internals in Rust" findings of
`ppm-rs-notes/sdk-audit.md`. The low-risk comment rewording there still applies.

## 7. Risks and open questions for anh

1. **One host is a shared failure point.** A host crash cuts every live Claude chat at once, as a TS server crash
   does today. The alternative is two host processes, *live* (queries) and *reader* (`session.*`). A reader that
   crashes or hangs on a huge transcript would then never cut a turn. It costs +40 MB and one more process. **Keep
   one, or split?** (Recommendation: one, with the Worker; split only if step 1/2 numbers show stalls.)
2. **Packaging C ties Claude to the user's Bun.** Is a hard requirement of Bun ≥ 1.3.11 (≥ 1.4.4 on Windows)
   acceptable, or should releases carry the compiled host (A, +~100 MB per platform)?
3. **Redistribution.** Under A, ppm-rs's npm packages contain the SDK's code, as TS's binary archives already do.
   Under C, npm fetches it from Anthropic's registry. This is a fact for anh and hienlh, not legal advice.
4. **SDK pin vs CLI version.** The SDK stays at 0.3.322, while the CLI is whatever `claude` is on PATH (2.1.332
   here), as with TS compiled. Upgrading the SDK becomes a version bump plus the paired suites. **Same policy as TS?**
5. **Undeclared methods.** `getSettings`, `askSideQuestion` and `getContextUsage` are in `sdk.mjs` but not in
   `sdk.d.ts` (TS calls them that way too). An SDK update can drop them. The host reports "unsupported", and Rust
   falls back to what it shows when the CLI is not live.
6. **Behaviour changes that suites may expose:** the fork/rename deviations (`docs/deviations.md:128`) and
   `/messages` on odd transcripts will now match TS exactly. Where ppm-rs had deliberately fixed a TS bug in these
   paths, keep the fix in Rust around the host call, or drop it?
7. **Windows handle clearing via `bun:ffi`** is new code in the host, with no TS precedent for clearing the
   host's own std handles. It needs the Windows VM in step 1, not only in step 7.
