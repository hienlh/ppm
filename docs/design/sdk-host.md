# SDK host: one Bun process for the Claude Agent SDK

Status: **design, for anh's review. Nothing is implemented.** Branch `design/sdk-host`, base main c2ec5ca7.
TS reference: `~/Projects/ppm` d9655127, `@anthropic-ai/claude-agent-sdk` 0.3.322.
Revision 2 addresses review a35c4c05 (six blockers). Revision 3 addresses its re-check (fragment encoding,
interleaving) and records anh's packaging decision (card c4d91d5d). Revision 4 records anh's decision to match TS
around the host calls (card 996503c4): no file guard or `fileId` before `session.*`, and the deviations that touch
the host calls follow TS (§1, Deviations removed).

## TL;DR

- ppm-rs starts **one** Bun process per server, the *SDK host* (`app/scripts/sdk-host/main.js`). It loads only
  `@anthropic-ai/claude-agent-sdk` at `package.json`'s exact pin (0.3.322 when this was designed, as TS pins it;
  0.3.357 since ppm/441, see docs/deviations.md) and a few PPM TS helpers ported next to it.
- Rust and the host talk over **JSON Lines on the host's stdin/stdout**, with transport-level fragments, so a
  message of any size gets through (§2). The host calls the SDK the way `src/providers/claude-agent-sdk.ts` does.
  Every decision (permissions, Smart approvals, hard limits, accounts, env, options, MCP endpoints, trace) stays
  in Rust. The host moves frames and callbacks. The SDK reads transcripts by path, exactly as in TS.
- Callbacks are bound to a host generation and a query. A late answer can never approve another call (§2).
- A session is resumed only once its previous CLI is gone. Two CLIs never write one transcript (§3).
- The host replaces Rust's own Claude protocol code and its SDK ports (`claude_messages.rs`, the title reader
  `history.rs:316-552`, `chat_fork.rs`'s fork writer). Every place Rust starts `claude` moves to it, the proxy and
  the one-shots included.
- **Packaging, decided (anh, card c4d91d5d, 2026-12-05): option C, the `bun` on PATH**, as ppm-rs's extension
  host already uses. The SDK comes from npm. Without Bun, **Claude stops working entirely**, where today only
  extensions fail.
- **Cost:** about +52 MB RSS (reviewer's measurement; mine was +38–41 MB on Bun 1.3.11) and ~70 ms once at host
  start. Each frame costs one extra pipe hop.

---

## 1. Scope

### Moves to the host (SDK-backed)

| Today in Rust | Host replaces it with | TS reference (d9655127) |
|---|---|---|
| `claude.rs` `Connection` spawn, `initialize`/`initialize_within` (incl. the 2.1.332 "frames before init" fix), `ControlRouter`/`Controller`, `control_cancel_request` | `query()` + `Query` methods | `src/providers/claude-agent-sdk.ts:164-176` (`startQuery`), `src/providers/claude-cli-process-group.ts` |
| Raw `control_request`/`control_response` handling in `chat/socket.rs` (~30 sites: `can_use_tool`, `hook_callback`, `interrupt`, `background_tasks`) | `call`/`reply` frames (§2). The decision code in socket.rs stays, only the transport changes. | `canUseTool`, `buildToolHooks` in `src/providers/claude-agent-sdk-query-options.ts` |
| Warm and spare CLIs, and the parked CLI a turn adopts (`socket.rs:4374-4376`, park `:5574`; `chat/claude_warm.rs`, `chat/claude_spare.rs`) | Host-held `Query` objects, addressed by `q` | `prewarm` `claude-agent-sdk.ts:1213`, `src/providers/claude-warm-spare.ts`, `claude-one-shot-spare.ts` |
| `/context`, `/btw` through the parked CLI's Controller (`socket.rs:4217-4219`, `chat/claude_live.rs:14,23`) | `query.control` | `claude-agent-sdk.ts:3255`, `:3269-3281` |
| MCP sign-in and status (`basic/mcp_auth.rs`: status/reconnect, `mcp_authenticate` `:514`, `mcp_oauth_callback_url` `:597`) | `query.control` (`mcpServerStatus`, `reconnectMcpServer`, `mcpAuthenticate`, `mcpSubmitOAuthCallbackUrl`) | `src/services/mcp-oauth/mcp-oauth-flows.ts:100,144,178,216`, `src/services/mcp-oauth/mcp-status-probe.ts:54` |
| Slash commands (`chat/slash.rs`) | `query.control` `supportedCommands` | `src/services/slash-discovery/sdk-commands.ts:65-79` |
| `chat/claude_messages.rs` (all of it but `compactions_from`) | `session.messages` = PPM's `readSessionMessages` + SDK `getSessionMessages` | `src/providers/claude-transcript-tail.ts:24,167-178` |
| `chat/history.rs:316-552` (title reader, disk listing) | `session.list` / `session.info` | `claude-agent-sdk.ts:683,737,793`; `src/server/ws/chat.ts:2344,3968,4014` |
| `basic/chat_fork.rs:27-100` (`fork_prefix`) | `session.fork` | `claude-agent-sdk.ts:865-874` |
| Rename via our own `custom-title` write | `session.rename` | `src/services/chat-session-admin.ts:20`, `src/services/session-collab/collab-env.ts:112` |
| Proxy turns (`proxy/agent.rs:125`, raw `-p` stream-json) | `query.open` | `src/services/proxy-sdk-bridge.ts` |
| One-shots: `claude.rs` `complete_once`/`one_shot_completion`/`check`, `git/message.rs:52`, `journal/summary.rs:50`, `logs/issues.rs:370`, `org/rules/guard.rs:785,902`, `smart_approval/judge.rs:189`, `speech/voice.rs:745`, `extensions/host.rs:248` (`ai:complete`) | `query.open` with the options `claude-complete-once.ts` builds | `src/providers/claude-complete-once.ts`, `claude-one-shot-spare.ts` |
| Other spawners: `group_chat/engine.rs:459`, `schedules/run.rs`, `schedules/script/ctx.rs`, `chat/usage.rs:71-86` (`get_usage` as the initialize request) | `query.open` / `query.control` per TS | each one's TS counterpart (checked in step 0) |

### Stays in Rust

- **All policy:** `allowed_tools.rs`, Smart approvals, hard limits, remembered approvals, design policy, heavy-gate,
  file-write capture (`basic/file_changes/capture.rs`). Rust answers the host's callbacks with the same JSON it sends
  the CLI today (`hookSpecificOutput…`, `{behavior, updatedInput}`).
- **Building the options and the env:** `chat/claude_spawn.rs` stops producing argv and produces the TS
  `buildQueryOptions` object (`claude-agent-sdk.ts:1069-1131`), with `env` built exactly as `buildQueryEnv`
  (`:541-620`) builds it (§5, Env). The warm/spare fingerprint (`spawnFingerprint`) is computed over that object.
- Accounts, token rotation, the MCP endpoints and their tokens, CLI path resolution (`PPM_RS_CLAUDE_CLI` / PATH
  `claude`, passed as `pathToClaudeCodeExecutable`), the chat socket, session trace, turn stop, notifications, the
  warm/spare *pool policy* (the host only holds the `Query`), memory guard, leftover-process slices
  (`CLAUDE_CODE_SHELL_PREFIX` arrives as env).
- PPM's own transcript readers, which are not SDK code: `basic/jsonl_parse.rs`, the turn index (`session_turns`),
  `compactions_from`, search indexing.
- Codex, Antigravity and Cursor are untouched.

### Deviations removed (follow TS, anh, card 996503c4)

Where a ppm-rs deviation touches a host call, the host plan follows TS. Step 9 updates `docs/deviations.md`:

| `docs/deviations.md` | ppm-rs today | After the host plan |
|---|---|---|
| `:129` `ppm chat rename` / `PATCH …/chat/sessions/:id` on a chat with no transcript yet (anh's note said `:128`; the row is `:129`) | Accepts the rename, prints `Renamed: …` | SDK `renameSession` fails: `Session <id> not found …`, exit 1, as TS. Row removed. |
| `:62` (tab-tools row) `PATCH …/chat/sessions/:id` title on a Cursor chat | Answers 200 | Stores the title, then answers 500 (no transcript for the SDK to rename), as TS. That sentence removed. |
| `:40` "fork is not compaction-aware" | `fork_prefix` copies records | SDK `forkSession`, compaction-aware as TS. That clause removed; edit-group / extension-binding carry and Codex at-message fork stay (PPM-side, not host calls). |
| `:32` chat list, `:132` `ppm chat list` | Claude titles and listing read by Rust | Read through `session.list` / `session.info`. The Claude part already matched TS and now comes from the same SDK code; the other-provider parts are unchanged. |

Not a `deviations.md` row, also removed: the transcript `open_regular_nofollow` + `protected.refuses` check before
reads (`history.rs:58-66`) and `open_claude_transcript_safe`'s symlink rule inside the projects root
(`history.rs:342-371`). The SDK opens transcripts by path and follows symlinks, as in TS.

Why the line is drawn here: the host must be replaceable and restartable at any time. Anything that holds a
decision, a database row or a card lives in Rust. The host holds only `Query` objects and their CLIs.

## 2. Protocol (Rust ↔ host)

**Framing.** One JSON object per line, UTF-8, `\n`-terminated, on the host's stdin (Rust → host) and stdout
(host → Rust). Each side has a single writer task that writes whole lines, so no line is ever cut by another.
stderr carries the host's log lines, which go to `ppm.log` with a `[sdk-host]` prefix. The host never logs a frame
body (bodies carry tokens).

**Fragments (no size limit per message).** A frame whose UTF-8 JSON is over 3 MiB is sent as fragments:
`{"t":"frag","f":<n>,"k":"<stream key>","data":"<base64>","last":false}` … `"last":true`.
- **Encoding.** The writer encodes the whole frame to UTF-8 **bytes** (`Buffer.from(json, "utf8")` in the host,
  `serde_json::to_vec` in Rust) and cuts the bytes into 3 MiB pieces. Each piece is base64 in `data`. The receiver
  decodes each `data` and appends the **bytes**. It parses the frame (`serde_json::from_slice` / `JSON.parse` of
  `buf.toString("utf8")`) only after the `last` piece arrives.
  - A cut can fall inside a multi-byte character, or between the two halves of a surrogate pair. That is harmless,
    because nothing is decoded as text before the bytes are joined. Never slice the JSON *string* (UTF-16 units in
    JS): a lone `\ud83d` in a piece is refused by serde_json.
  - Base64 keeps each line's size fixed, at 4/3 of the piece. Re-escaped JSON text could grow several times.
- **Line limit.** A fragment line is ≤ 4 MiB + ~200 bytes of envelope. A frame that is not fragmented is ≤ 3 MiB of
  JSON. The reader therefore refuses any line over **8 MiB**. That is a protocol error: the host is restarted (§3).
  Neither side ever needs a longer line.
- **Total limit.** 1 GiB per reassembled frame, a memory bound well above any transcript tail Rust reads today. Over
  it, the request fails with `too_large` (never an empty chat). This replaces the 64 MiB `MAX_FRAME` idea: a
  never-compacted chat's history (`history.rs:57-69`) has no size limit of its own.
- **Interleaving.** Fragments of different frames **interleave**, one fragment per write. The writer keeps one queue
  per *stream key* `k`: `q:<queryId>` for `ev`/`call`/`cancel`, `id:<n>` for a `res`, `ctl` for everything else.
  - It takes turns between keys. A small frame (an approval `call`, an `ev` of a running chat) therefore waits
    behind at most one 4 MiB fragment line (~1–3 ms), never behind a whole 100 MB–1 GiB `session.messages` answer.
  - **Order within a key is kept:** a key's next frame starts only after its current frame's last fragment, so one
    query's messages are never reordered.
  - The receiver keeps one buffer per `f` and drops it if the host restarts.

**Frame kinds.**

```jsonc
// host → Rust, first line after start; gen is the generation Rust passed in PPM_SDK_HOST_GEN
{"t":"hello","protocol":1,"gen":7,"sdk":"0.3.357","bun":"1.x.y","pid":1234}
// Rust → host request, host → Rust response
{"t":"req","id":17,"op":"query.open","args":{…}}
{"t":"res","id":17,"ok":true,"result":{…}}          // or "ok":false,"error":{"message":"…","code":"…"}
// host → Rust: stream of one query
{"t":"ev","q":"<queryId>","kind":"message","msg":{…SDKMessage…}}
{"t":"ev","q":"…","kind":"spawned","pid":4321,"startTime":"…"}   // CLI pid (= pgid on Unix) + start time
{"t":"ev","q":"…","kind":"stderr","line":"…"}
{"t":"ev","q":"…","kind":"end","error":null}
{"t":"ev","q":"…","kind":"exit","code":0,"signal":null}
// host → Rust callback (the SDK is waiting on it), Rust → host reply
{"t":"call","gen":7,"q":"…","id":"<uuid>","kind":"canUseTool","tool":"Bash","input":{…},"ctx":{"toolUseID":"…","suggestions":[…]}}
{"t":"call","gen":7,"q":"…","id":"<uuid>","kind":"hook","event":"PreToolUse","name":"approve-write","input":{…},"toolUseID":"…"}
{"t":"reply","gen":7,"q":"…","id":"<uuid>","ok":true,"result":{"behavior":"allow","updatedInput":{…}}}
{"t":"cancel","gen":7,"q":"…","id":"<uuid>"}          // host → Rust: the SDK aborted that call's signal
```

**Callbacks are bound (blocker 1).** This is the TS trap "late reply from a dead worker" (`openWorkerChannel`).
- The call id is a fresh UUID, never a counter. `gen` is the host generation: Rust increments it at every host
  start and passes it in `PPM_SDK_HOST_GEN`, and the host echoes it in `hello`.
- A `reply` carries `gen`, `q` and `id`. The host settles a pending call only when all three match one it is
  holding, and drops anything else with a log line (`stale reply dropped`).
- On a host restart, Rust drops every pending callback of the old generation (and withdraws its card) **before**
  reading the new host's `hello`. It never sends a reply whose `gen` is not the current one.
- When a query closes, the host rejects its pending calls. A reply for a closed `q` is dropped.

**Ops.** Each op maps 1:1 to an SDK call in TS.

| Op | Args → result | SDK call | TS site |
|---|---|---|---|
| `query.open` | `{q, options, hooks, canUseTool:bool, stderr:bool, groupGraceMs}` → `{}` | `query({prompt: channel, options})` through PPM's spawn wrapper (§5) | `startQuery` `claude-agent-sdk.ts:164`; `prewarm` `:1270`; `sendMessage` `:1294`; `src/services/proxy-sdk-bridge.ts`; `claude-complete-once.ts` |
| `query.send` | `{q, message, priority}` | push onto the streaming-input channel | `createMessageChannel` `:185-225`, `priority` `:1338` |
| `query.endInput` | `{q}` | `controller.done()` | same |
| `query.interrupt` | `{q}` | `q.interrupt()` | `:974` |
| `query.close` | `{q}` → `{exited:true, code, signal}` | `q.close()`, **answered only after the CLI process has exited** | provider dispose paths |
| `query.control` | `{q, method, args}` → result | allowlist: `initializationResult`, `getSettings`, `getContextUsage`, `askSideQuestion`, `supportedCommands`, `mcpServerStatus`, `reconnectMcpServer`, `mcpAuthenticate`, `mcpSubmitOAuthCallbackUrl`, `backgroundTasks`, `stopTask`, `cancelAsyncMessage` | `:173`, `:3212-3213`, `:3255`, `:3281`, `src/services/slash-discovery/sdk-commands.ts:79`, `:3193`, `:3188`, `src/services/mcp-oauth/mcp-oauth-flows.ts:100,144`, `:969`, `:3298`, `:943` |
| `session.messages` | `{dir, sessionId}` → `{messages, tailStart}` | `readSessionMessages` (port of `claude-transcript-tail.ts`) → `getSessionMessages` | `claude-transcript-tail.ts:167-178` |
| `session.list` | `{dir, limit, offset}` → `SDKSessionInfo[]` | `listSessions` | `:737`, `ws/chat.ts:2344` |
| `session.info` | `{dir, sessionId}` → info or null | `getSessionInfo` | `:683`, `:793` |
| `session.fork` | `{dir, sessionId, upToMessageId?, title?}` → `{sessionId}` | `forkSession` | `:865-874` |
| `session.rename` | `{dir, sessionId, title}` | `renameSession` | `src/services/chat-session-admin.ts:20` |
| `host.ping` | → `{rss, heapUsed, queries}` | none | none |
| `host.shutdown` | `{graceMs}` | close every query, wait for the CLIs, exit 0 | none |

A method the pinned SDK lacks (`getSettings`, `askSideQuestion`, `getContextUsage` are in `sdk.mjs`, not
`sdk.d.ts`) answers `{"ok":false,"error":{"code":"unsupported"}}`. Rust then shows what it shows when the CLI is
not live, as TS does (`claude-agent-sdk.ts:3275`).

**`options` is the TS object, as JSON**, built in Rust exactly as `buildQueryOptions` builds it:
`pathToClaudeCodeExecutable`, `executable`, `sessionId`/`resume`, `forkSession`, `cwd`, `systemPrompt`,
`settingSources` (`[]` when isolated, else `["user","project"]`), `env` (complete, §5), `settings`, `allowedTools`,
`disallowedTools`, `mcpServers`, `strictMcpConfig`, `permissionMode`, `allowDangerouslySkipPermissions`, `model`,
`effort`, `maxTurns`, `maxBudgetUsd`, `thinking`, `betas`, `includePartialMessages`, `promptSuggestions`. One-shot
and proxy options follow `claude-complete-once.ts` and `proxy-sdk-bridge.ts`. Functions cannot cross a pipe, so
three keys are replaced:

- `hooks` = `{"PreToolUse":[{"matcher":"Write|Edit|…","callbacks":["capture-write"],"timeout":N}],
  "PostToolUse":[…], "PostToolUseFailure":[…], "UserPromptSubmit":[…]}`. The host supports all four events. It
  builds one function per callback name, sends a `call` with `kind:"hook"` and the event, and returns Rust's reply
  verbatim. The names are today's (`capture.rs:13`: `capture-write` on Pre/Post/PostFailure, `heavy-gate`,
  `approve-write`, `hard-limit`). `UserPromptSubmit` is new to Rust (TS `buildToolHooks`) and gets its own step (§6).
- `canUseTool: true` → a function that sends `kind:"canUseTool"` and returns the reply. It wires the SDK's
  `signal` to a `cancel` frame.
- `stderr: true` → `stderr` events. The spawn is always the PPM wrapper (§5).

**MCP config never reaches argv.** Rust sends `mcpServers` inside the `query.open` frame (a pipe, not argv). The
host does what `moveMcpServersToConfigFile` does: it writes `<ppm dir>/claude-mcp-config/<uuid>.json` (0600, in a
0700 folder), passes the path, and deletes the file once `initializationResult()` settles, or after 10 minutes.
Rust's `Access::path()` contents are merged into that one object.

**`session.*` and files (anh, card 996503c4: match TS).** No guard and no `fileId` in front of the SDK: Rust sends
`{dir, sessionId}` and the SDK reads the transcript by path, following symlinks, exactly as TS does.
`session.fork`, `session.rename` and `session.list` take the same arguments as their TS calls.

**A transcript replaced by rename.** The vault redactor replaces a transcript by rename after each turn
(`vault/redactor.rs:305`, as `transcript-redactor.ts` does in TS). Where ppm-rs still does work TS does not, that
rename must never produce an error or an empty chat:
1. The host's `readSessionMessages` port (`claude-transcript-tail.ts`) gives the same answer as TS, but opens the
   transcript once and runs the size check, the backward scan for the boundary and the record read on that one
   descriptor. A rename in between leaves the descriptor on the old, complete file; it never mixes offsets from one
   file with bytes of the other. The cases where TS hands the path to the SDK stay exactly as in TS.
2. Rust's `compactions_from(tailStart)` reads the file again with the offset the host answered. If the file was
   replaced in between, the offset can land mid-line: the partial line is skipped and reading goes on. The worst
   case is one missing compaction figure, never an error and never an empty history.
3. An SDK read that fails because the file vanished for an instant (never seen with rename on one filesystem, but
   cheap to cover) is retried once before the error reaches the UI.

**Ordering rules.**
- Callbacks are separate frames, so an approval reaches Rust's select loop immediately. The TS trap "an approval
  must wake the turn's loop" (`claude-approval-queue.ts`) cannot occur. Rust must still read `call` and `ev`
  frames in the same select and never block one on the other.
- The host never times out a callback. The hook `timeout` is the CLI's (`PERMISSION_HOOK_TIMEOUT_SECONDS`).
- When the SDK's iterator throws after an error `result` (`Claude Code returned an error result: …`), the host
  sends `end` with `error`, and Rust shows nothing twice (`claude-session-missing.ts`).
- "No conversation found" stays a Rust decision (do not resume again), as in TS.

## 3. Lifecycle

- **Start.** Rust starts the host when the server starts, in the background (70 ms import, measured), so the
  first chat does not wait.
  - Command: `bun --config=<ppm dir>/sdk-host/bunfig.toml <app>/scripts/sdk-host/main.js`. That bunfig is an
    empty file PPM writes, so `~/.bunfig.toml` and any project `bunfig.toml` are not read. Dotenv autoload is
    turned off too (flag checked on the pinned Bun in step 1; the test is in §5).
  - Environment: `cwd = <ppm dir>/sdk-host/`; `env_clear()` plus only `PATH`, `HOME`/`USERPROFILE`,
    `SystemRoot`/`TEMP` on Windows, `LANG`, `PPM_RS_HOME`, `PPM_SDK_HOST_GEN`.
  - stdin/stdout are piped. Rust waits for `hello` and checks `protocol == 1`, `gen`, and `sdk == "0.3.357"` (the pin in package.json).
  - At every start the host deletes what is left in `claude-mcp-config/`: files of a dead generation.
- **Health.** `host.ping` every 10 s. Three misses in a row (5 s each) count as a hang: Rust kills the host and
  restarts it. If RSS stays over 1.5 GB for 3 pings while no query is live, Rust recycles the host quietly.
- **No two CLIs on one session (blocker 2).** Rust keeps, per Claude session, the last CLI's `pid` + `startTime`
  from `spawned` and clears it on `exit`.
  - Before any `query.open` that names that session (`resume`, `sessionId`, a warm spare taken over), Rust checks
    that the CLI is gone. If it is still running (same pid *and* start time), Rust SIGKILLs its group (on Windows,
    its tree by lineage), waits for it to exit (bounded at 5 s), and only then opens. If it cannot confirm the
    exit, the turn fails with "the previous Claude process for this chat did not stop"; it does not open a second
    one.
  - `query.close` itself answers only after the CLI has exited, so the ordinary restart paths (mode change, token
    rotation, idle release) never overlap either.
- **Host death (crash, hang kill, OOM).**
  1. Rust learns of it from the process exit, not only from stdout EOF.
  2. Every open query ends. Rust emits the turn's error ("Claude host stopped, exit N; this turn was cut"), the
     `turn_stop` and the `done`, withdraws pending cards of that generation, and empties the warm/spare pools.
     In-flight `session.*` reads are retried once after the restart (they are idempotent). `session.fork` is not
     retried.
  3. Rust sweeps what the dead host left:
     - SIGTERM to each recorded CLI group, SIGKILL 20 s later (Rust's copy of `endProcessGroup`). The rule above
       still holds: a resume in those 20 s SIGKILLs first.
     - On Linux, the chat sessions' slices (`app-ppmchat-<instance>-<session>.slice`) are swept for orphan stdio
       MCP servers that left the CLI's group.
     - On Windows, the recorded pids' trees are killed by lineage.
     - Leftover files in `<ppm dir>/claude-mcp-config/` are deleted.
  4. Restart with backoff 0.5, 1, 2, 4 … up to 30 s, reset after 60 s healthy. After 5 crashes in 2 minutes Rust
     stops, and every Claude chat answers "Claude is unavailable: the SDK host keeps failing" plus the last stderr
     lines. Codex and the other providers keep working.
  5. The next message to a cut chat resumes the session (`resume: <id>`), as after a TS restart. Restart-news lists
     the cut chats.
- **Rust dies.** The host exits on stdin EOF. Before exiting it closes every query, so the CLIs get SIGTERM in
  their groups. `PR_SET_PDEATHSIG` is not used: it fires when the *spawning thread* exits, and tokio's blocking
  pool retires threads, which would kill a healthy host. On Windows the host is in a Job object with
  `KILL_ON_JOB_CLOSE`.
- **Server shutdown, upgrade or self-replace.** Rust sends `host.shutdown {graceMs: 5000}` and the host closes
  every query and waits for its CLIs. Rust waits up to 6 s and then kills.

## 4. Packaging

**Facts.**
- The ppm-rs npm packages (`scripts/npm-packages.ts`) ship no Bun. But ppm-rs already **needs `bun` on PATH**: the
  extension host is `Command::new("bun")` on `app/scripts/extension-host/main.js` (`extensions/host.rs:25`), and
  the systemd unit puts `~/.bun/bin` first (`docs/cutover.md:42`).
- **What changes if Bun is missing:** today only extensions (Git Graph) and the converters fail. With the SDK host,
  **every Claude chat, one-shot, Smart approval judge and proxy turn fails**. Codex, Antigravity and Cursor keep
  working.
- TS's npm package runs `src/index.ts` with Bun, so npm installs the SDK **and** its platform package, which
  carries the native `claude` CLI. TS's binary archives compile the SDK into the binary and copy the platform
  `claude` into `cli/` (`scripts/release.sh:316-334`).
- Measured sizes (linux-x64): Bun 1.3.11 runtime 99 MB; SDK package 5.0 MB (`sdk.mjs` 1.38 MB); SDK platform
  package 327 MB (the `claude` binary). Windows and macOS are measured in step 7.

| Option | Size per platform package | Notes |
|---|---|---|
| **A. Compile the host** (`bun build --compile --target bun-<os>-<arch>`, cross-compiled from Linux) | +~100 MB | No Bun needed: Claude works on any install. The SDK is bundled into our binary, which is the same redistribution as TS's archives. Must be built with Bun ≥ 1.4.4 for Windows (`release.sh:133-137`). Compiled-binary dotenv/bunfig autoload must be off. |
| **B. Ship a Bun runtime** next to the binary + host `.js` | +~100 MB | Like A, but two files; nothing gained over A. |
| **C. Use `bun` on PATH** + host `.js` in `app/` | +~50 KB | Bun is already required for extensions. The SDK comes from npm, as an exact-pinned dependency of the main package (`0.3.322`), so npm also installs its optional platform CLI (~320 MB), as TS's npm package does. The host is bundled with `--external @anthropic-ai/claude-agent-sdk` and resolves it from `node_modules` up the tree. The cutover folder already carries `node_modules/` and a `package.json` pinning the SDK (`docs/cutover.md:62`). |

**Decision: C, with a Bun version floor** (anh, card c4d91d5d, 2026-12-05).
- The host refuses to start on Bun < 1.3.11 on Linux/macOS or < 1.4.4 on Windows.
- A missing or old Bun shows as a Claude chat error that names the fix (install or upgrade Bun), and as a WARN at
  server start.
- The CLI that runs is the one Rust resolves today (PATH `claude` / `PPM_RS_CLAUDE_CLI`), passed as
  `pathToClaudeCodeExecutable`, as TS's compiled build does.
- *If ever needed later:* A (a compiled host) changes packaging only, not the protocol. It would bring back the
  redistribution question, because the SDK would then sit inside our packages.

## 5. RAM, latency, security, Windows

- **RAM.** About +52 MB RSS for the host (review a35c4c05's measurement). Mine on Bun 1.3.11 was 76–79 MB with the
  SDK imported against 38 MB bare. Step 1 records the figure with 10 warm queries. `readSessionMessages` must be
  the only path to `getSessionMessages`: in TS, the whole-file read once cost 5.7 GB. That is why the RSS recycle
  exists (§3).
- **Latency.** One extra hop per frame, plus a JSON parse and stringify on each side: tens of µs for an ordinary
  frame, roughly 1–3 ms per MB for a big tool result (estimate; step 1 measures p50/p99 on `p5-chat`). CLI boot
  (~1.4 s) is unchanged. Host start is paid once per server.
- **Event loop and pipe.** `session.*` ops run in one Bun Worker inside the host, so reading a large history does
  not stop the host's loop. Its answer is fragmented and interleaved per stream key (§2), so sending it delays a
  live chat's frames by at most one fragment line (~1–3 ms), approvals included.
- **Secrets.** Tokens and MCP tokens never appear on any argv: options travel on the pipe and MCP servers go into a
  0600 file (§2). The host logs op names and ids only. The CLI's env carries `CLAUDE_CODE_OAUTH_TOKEN`, as in TS
  and ppm-rs today (readable only by the same user).
- **Env (blocker 3).** The CLI's env must be exactly what TS `buildQueryEnv` (`claude-agent-sdk.ts:541-620`) builds.
  Today Rust does not do this: `claude.rs:332-335` only `env_remove`s the auth keys, and only when the chat has an
  account token. A chat without one inherits the server's env, so a key exported in the service's environment or
  loaded from a project's `.env` (`docs/lessons-learned.md` ".env poisoning via project cwd") reaches the CLI.
  Step 4 ports `buildQueryEnv` into Rust as one function:
  - `base` = `claudeChildBaseEnv` (Rust's `strip_claude_child_env`: drop `EMBEDDED_SEARCH_TOOLS` for every chat,
    `RIPGREP_CONFIG_PATH` for the Assistant).
  - Always set **all four** auth keys, `""` when unused: `ANTHROPIC_API_KEY`, `CLAUDE_CODE_OAUTH_TOKEN`,
    `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`. The precedence is settings `api_key` > account token > shell >
    `""`, the self-proxy rule blanks both keys (`:573`, `:582-585`), and the `base_url` precedence follows `:577-579`.
  - Plus `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS`/`CLAUDE_CODE_ENABLE_TASKS`, `CLAUDE_CODE_DISABLE_ARTIFACT`,
    `CLAUDE_CONFIG_DIR`, `CLAUDE_CODE_ENTRYPOINT=ppm`, and the session-process env (`apply_cli_env`).
  - The cache-TTL reader (`claude_warm.rs:211`, `credential_cache_ttl_ms`) is a function of its own, the port of
    TS `promptCacheTtlMs` (`claude-agent-sdk.ts:1046`). It does not call `query_env`; it reads the same precedence
    (settings, account, shell), so the two agree only as long as both follow it.
  - The host passes `env` untouched and never merges its own `process.env`. It is started with a cleared env (§3),
    so nothing of the server's env reaches the CLI unless Rust put it in `env`.
  - **Test:** as TS (`claude-agent-sdk.ts:565`), a key in the server's own env with no setting or account is the
    shell's and reaches the CLI; what is kept out is the project's `.env`. Start the CLI in a project whose `.env`
    sets the auth keys, with no key in the server env, and assert the CLI sees `""` for each, while a variable only
    that `.env` sets does reach it (fake CLI prints its env), so the trap is live (`query_ops.rs`). The paired suites,
    which run with a key in the server's env and reach the fake API with the switch on, check the shell precedence.
    The same test with a poisoned `.env` in `$HOME` and a `~/.bunfig.toml` that sets `env` checks that the host
    itself does not load them (`host_life.rs`).
- **PATH.** Rust passes the env and the CLI path explicitly. The host's own PATH matters only for finding `node`
  when `executable: "node"` is set (a `.js` CLI on Windows, `needsNodeInterpreter`).
- **Process groups (Unix).** The host's spawn is a port of `claude-cli-process-group.ts`: `detached: true`, then on
  exit SIGTERM the group and SIGKILL it 20 s later. It reports `spawned` with pid and start time, so Rust's spawn
  tracker, memory guard, idle release, the no-overlap rule (§3) and leftover sweep keep working.
- **A Stop (`query.close`).** It returns at once, as TS `abortQuery`. The SDK's `close()` ends the CLI's input,
  SIGTERMs it 2 s later and SIGKILLs it 5 s after that (`sdk.mjs`, `jXe=2000`); that is all TS gives a closed CLI.
  Rust sends `groupGraceMs: 7000`, so the host SIGKILLs the group at the SDK's own 7 s and never earlier: a CLI still
  writing the stopped turn into its transcript is not cut short. The session's next open waits for that close to be
  answered, at most 8 s, before the no-overlap rule (§3) may kill anything. Measured with the real CLI (2.1.322)
  against a fake API, 5 runs each: an idle CLI exits 4-14 ms after its input closes; one mid-turn does not exit on
  its input closing at all, and exits ~10 ms after the SDK's SIGTERM, i.e. ~2.01 s after the close. So the message
  after a Stop mid-turn waits ~2 s; only a CLI ignoring SIGTERM makes it wait the full grace.
- **Windows.**
  - The host runs in a Job object with `KILL_ON_JOB_CLOSE`, so the host and its CLIs end with Rust.
  - **Measure before writing any FFI (step 1).** Does a CLI spawned by the host inherit the host's stdin/stdout pipe
    handles (so Rust never sees EOF), or any socket? Check with a handle dump of the CLI, as
    `windows-socket-inheritance.ts` was checked.
  - Only if the measurement shows a leak: clear `HANDLE_FLAG_INHERIT` on the host's std handles at start and on
    everything else before each spawn (port of `windows-socket-inheritance.ts`, via `bun:ffi`).
  - Either way, Rust detects host death by process exit, not EOF.
  - The host opens no sockets (PPM's MCP servers are HTTP, reached by the CLI).
  - No process groups: Rust kills by lineage from the `spawned` pids (child no older than parent).
  - Bun ≥ 1.4.4 is required on Windows.

## 6. Plan (small steps, behind `ai.claude_sdk_host` until the last)

Every step is checked with paired suites against TS d9655127, run through `ppm-rs-heavy`.

| # | Step | Proof | Rust removed after |
|---|---|---|---|
| 0 | Inventory: each Rust spawner's TS counterpart, final op and option list. Doc only. | Review | none |
| 1 | Host skeleton (`scripts/sdk-host/`): hello/gen, fragments, ping, shutdown, Worker for `session.*`, bunfig/dotenv off. Rust `sdk_host` module: spawn, framing, health, restart, crash loop, sweep, Job object. Windows inheritance measured on the VM. | Unit tests with a fake host: fragments up to 1 GiB−1 and `too_large` above; a frame whose 3 MiB cut falls inside a surrogate pair (emoji) and inside a 3-byte UTF-8 character, parsed intact; a line over 8 MiB refused; a 200 MB `res` interleaved with a running query's `ev`/`call` frames, the `call` arriving within one fragment and each key's order kept; a stale `reply` of an old gen or closed `q` dropped; new `p16-sdk-host-life.mjs` (kill -9 the host mid-turn → turn error, sweep, restart, resume); bunfig/`.env` test; RSS/latency numbers | none |
| 2 | `session.messages`, `session.info`, `session.list`, by path as in TS | `basic-big-transcripts`, `basic-chat-reads`, `basic-chat`, `basic-chat-search`, `basic-turns`, `p15-cli-chat`; the transcript renamed (redactor-style) during the tail read and between the host's answer and `compactions_from` → full history, never an error or empty; a > 64 MiB never-compacted chat read whole; corpus diff of `/messages` and titles over `~/.claude/projects` (read-only copies), old Rust vs host | `claude_messages.rs` (but `compactions_from`), `history.rs:316-552` |
| 3 | `session.fork`, `session.rename` | `basic-chat-fork`, `p15-cli-chat` (rename of a chat with no transcript now exits 1 as TS; `basic-chat-fork` also checks a fork across a compaction) | `chat_fork.rs` `fork_prefix` |
| 4 | **Chat turns, in one piece:** `buildQueryEnv` port; `claude_spawn.rs` builds options; `query.open/send/endInput/interrupt/close`; PreToolUse/PostToolUse/PostToolUseFailure callbacks; the parked CLI, warm and spare CLIs, adoption by a turn; `query.control` for `/context`, `/btw`, background tasks, effort `getSettings`; the no-overlap rule | `p5-claude-initialize.py`, `p5-chat`, `p6-chat`, `p6-controls`, `p15-warm-cli`, `basic-chat-send`, `basic-chat-status`, `p5-approval`, `basic-approvals`, `p8-allowed-tools`, `p15-smart-approval-core`, `p8-remembered-approvals`, `basic-file-changes`, `basic-provider-file-capture`, `p2-chat-mode`, `p8-shared-context`, `p15-memguard`, `p8-tab-tools`, `p8-spec-mcp`, `p9-db-mcp`, `p9-design-mcp`; env test (§5); resume-while-old-CLI-alive test | `Connection` chat path, the control plumbing in `socket.rs`, `claude_live.rs`, the Controller |
| 5 | `UserPromptSubmit` hook (new to Rust): the prompt-turn binding TS does in `claude-prompt-turn-binder.ts` | The suites that read turn ids (`basic-turns`, `p8-assistant-task-restart`, card-reply flows in `p8-assistant*`) | none |
| 6 | MCP sign-in/status (`mcpServerStatus`, `reconnectMcpServer`, `mcpAuthenticate`, `mcpSubmitOAuthCallbackUrl`), slash `supportedCommands` | `basic-mcp-auth`, `p5-mcp`, `basic-settings-mcp`, `p8-settings-mcp` | `mcp_auth.rs` and `slash.rs` spawns |
| 7 | One-shots, proxy and the rest: `complete_once` + warm one-shot, `git/message.rs`, `journal/summary.rs`, `logs/issues.rs`, `org/rules/guard.rs`, `smart_approval/judge.rs`, `speech/voice.rs`, extension `ai:complete`, `proxy/agent.rs`, group chat, schedules (+ script `ctx.ai`), usage | `p15-smart-judge`, `p8-journal`, `p8-group`, `p8-schedules`, `p8-schedule-providers`, `p15-cli-schedule`, `basic-usage-claude`, `p10-proxy`, `p15-cli-d-usage` | `claude.rs` `complete_once`/`one_shot_completion`/`check`, the raw spawn in `proxy/agent.rs` |
| 8 | Packaging: host in `app/`, the SDK as a pinned dependency of the main npm package, Bun floor check and the missing-Bun error; measure sizes on all 5 platforms; Windows VM run of steps 1, 4 and 6. Outside an install, never look up the host script under the working directory (Bun would run a foreign repository's `scripts/sdk-host/main.ts`): find it from the executable's location or refuse (review of step 3). On Windows a host kill ends only the CLI's own PID, not the MCP servers it started (no process group there): check on the VM run whether they outlive it, and kill by lineage if so (review of step 4) | `npm-packages.ts --dry-run`; install from the packed tarball; Windows run; a p15 case for `ppm chat list` through the host | none |
| 9 | Flip the switch on, delete the old paths, update `docs/deviations.md` | Full gate | the rest of `claude.rs`'s protocol code, the switch |

Removed in total: ~700 lines of `claude.rs` protocol/handshake code (and its tests), `claude_messages.rs` + tests
(~1,400), ~240 lines of `history.rs`, ~75 of `chat_fork.rs`, the CLI handshake fix from c2ec5ca7, the raw spawn in
`proxy/agent.rs`, and the `control_*` plumbing in `socket.rs`. It also ends the "SDK internals in Rust" findings of
`ppm-rs-notes/sdk-audit.md`. The low-risk comment rewording there still applies.

## 7. Decisions taken (no question for anh)

- **One host, with a Worker for `session.*`** (was Q1). A second process would only isolate reads that the Worker
  already keeps off the live loop.
- **Undeclared SDK methods** (was Q5): answered `unsupported` and handled as "CLI not live", as TS does.
- **Windows handle inheritance** (was Q7): measured in step 1. FFI only if the measurement shows a leak.
- **SDK and CLI versions** (was Q4): follow TS. The SDK is pinned to the same version as the TS reference, and the
  CLI is the `claude` on PATH. An SDK bump is a version change plus the paired suites, as in TS.
- **Packaging** (was the first open question; anh, card c4d91d5d, 2026-12-05): option C, the `bun` on PATH, with
  the version floor of §4. A compiled host (A) stays only as a later option (§4).
- **Redistribution** (was the second open question): closed by that decision. Under C, ppm-rs's packages do not
  contain the SDK; npm fetches it from Anthropic's registry, as for TS's npm package. It would come back only with A.
- **ppm-rs's own fixes around the host calls** (was the third open question; anh, card 996503c4, 2026-12-05):
  match TS. No nofollow/protected check or `fileId` before `session.*`; the SDK reads by path. The deviations that
  touch host calls follow TS (§1, Deviations removed). One rule stays: where ppm-rs still differs from TS, a
  transcript replaced by rename never gives an error or an empty chat (§2).

## 8. Open question for anh

None.
