# SDK host: step 7 (one-shots, the Smart judge's warm one-shot, the OAuth proxy bridge, usage)

Branch `sdk-host-step7` from `6e5ca429` (the perf fix). Plan row: `sdk-host.md` §6, step 7; inventory rows C1–C13,
D-a–D-e (`sdk-host-inventory.md`). Everything new runs only with `ai.claude_sdk_host` on. With it off, every site
spawns the CLI or reads usage exactly as before.

Scope, as the PM set it (2026-12-05, after the inventory's Q1/Q4 came back open):

- In: the one-shots C1–C12, the judge's warm one-shot (C9), the OAuth proxy bridges (D-c), usage (D-e).
- Out, kept on their own CLI with the switch either way: the group chat's member turns (D-a) and router (C13), the
  prompt schedule run (D-b) and the agent proxy turns (D-d). TS runs all four as real chat turns
  (`chatService.sendMessage`: a persisted session, PPM's hooks and MCP servers, user and project settings), which is
  a rewrite of those features, not a moved spawn. It is a task of its own and **must land before step 9**, which
  deletes the old CLI code. A half-way port (a host query with chat options but no turn machinery) was ruled out.
- Out, noted below for a separate branch: differences at the callers, which are the same with the switch on or off.

## What was built

- **String prompts on the host.** `query.open` takes an optional `prompt` string and passes it to `query()` as TS's
  one-shot and proxy do (`claude-complete-once.ts`, `proxy-sdk-bridge.ts`): the SDK writes it as the one user message
  (`content: [{type: "text", text}]`) and handles the CLI's requests itself. `claude_host::Open.prompt`; `None` keeps
  the streaming-input channel.
- **One-shots (C1–C12).** Every one-shot goes through `claude::one_shot_completion`, which with the switch on opens
  `query({prompt, options})` on the host (`sdk_host::open_one_shot`) instead of spawning the CLI, and reads the answer
  with the same code as before (`read_one_shot`, shared with the warm path). The options are
  `sdk_host::one_shot_options`, TS `buildClaudeOneShotOptions` key for key:
  - `pathToClaudeCodeExecutable` (and `executable: "node"` for a `.js` CLI on Windows), as steps 4–6;
  - `cwd`: `<ppm dir>/one-shot`, whatever the caller passed (TS always uses that folder);
  - `model`, `systemPrompt` when given, `effort` when non-empty, `thinking: {type: "disabled"}` for `noThinking`;
  - `tools: []` or `["WebSearch"]`, `mcpServers: {}`, `strictMcpConfig: true`, `allowedTools` only with web search;
  - `outputFormat: {type: "json_schema", schema}` with a schema;
  - `settingSources: []`, `persistSession: false`, `maxTurns` 12 with web search, 3 with a schema, else 1;
  - `env`: `buildQueryEnv(undefined, account)` (`query_env` with no project and the call's account token).

  The callers needed no change: git message, journal summary, log issues, both org-rules checks, voice, extension
  `ai:complete` and a script's `ctx.ai` all reach `one_shot_completion`. A one-shot that runs in a process that is no
  server (no `Server` to build the env with) keeps spawning; `sdk_host::install_server` is set at server start.
  The caller's time limit drops the query, which closes it as a dropped chat connection does.
- **The judge's warm one-shot (C9).** `chat::one_shot_spare`, the port of `completeOnceWarm` and
  `claude-one-shot-spare.ts`. With the switch on, `claude_judge_ask` uses it; off, it stays cold.
  - One spare at a time, keyed by `[model, systemPrompt]` (TS `spareKey`), on the account picked when it started.
  - It is a one-shot query opened on the streaming input, so its CLI boots and waits. Taking it sends the user
    message TS's generator yields and ends the input (`Connection::end_input`).
  - Each call takes the spare and starts the next one beside itself. A spare nobody takes is dropped after 120 s
    (`SPARE_IDLE_MS`). A spare that fails for a reason other than the time limit falls back to a cold run, logged;
    a time-out is passed on.
  - Unlike TS's `usable()`, Rust cannot see an abort it did not make; it checks that the query has not ended
    (`Connection::has_ended`).
  - TS starts reading the spare's output as soon as it starts (`readOneShotRun` before `take`), so the CLI is never
    left blocked on its output and an early error marks it unusable. Rust reads only once it is taken:
    `read_one_shot` takes the whole connection, which also writes the prompt, so reading early would mean splitting
    `Connection` into a reader and a writer. The CLI is not blocked meanwhile, because the host reads its stdout and
    buffers the frames for Rust (1 MiB in-process pipe; a waiting CLI writes only its init frames). An early error is
    seen as an ended query, and the call runs cold. Left as is (review nit, step 7).
- **The OAuth proxy bridges (D-c).** `forward_via_sdk` and `forward_openai_via_sdk` (OAuth accounts, one turn) open
  `query({prompt, options})` on the host with TS's options (`proxy::agent::sdk_bridge_options`): `maxTurns: 1`, the
  mapped model, `systemPrompt` only when non-empty, `includePartialMessages` only when streaming, and `buildSdkEnv`'s
  env (the server's, the account's credential by its kind as below, `ANTHROPIC_BASE_URL` empty). As TS passes no
  `cwd` and no CLI path, neither does Rust: the SDK runs its own CLI in the host's folder. The old spawn added `cwd` =
  the proxy workspace, `--permission-mode plan` and stripped `EMBEDDED_SEARCH_TOOLS`; TS does none of these. Their
  frames are read by the same SSE and JSON converters as before (`ClaudeRun`, one reader for both kinds). The
  account's credential goes in by its kind, as `buildSdkEnv` does: an OAuth token in `CLAUDE_CODE_OAUTH_TOKEN`, an
  API key in `ANTHROPIC_API_KEY`. The OpenAI bridge takes any account. The first version put every token in the
  OAuth variable, which broke `/proxy/v1/chat/completions` for API key accounts with the switch on (review fix;
  p10-proxy's "which-credential" case).
- **Usage (D-e).** With the switch on, a refresh with no managed Claude account no longer asks the CLI `get_usage`.
  As TS's `refreshUsageNow` → `fetchLegacyClaudeUsage`, it reads the CLI's own login (the macOS Keychain item
  `Claude Code-credentials`, else `~/.claude/.credentials.json` under the real home) and asks
  `/api/oauth/usage` over HTTP with the request `accounts/claude_usage.rs` already makes for managed accounts
  (`fetch_for_token`, split out of `sample`). The answer is that reading (`session`, `weekly`, … and
  `limitResets`), as TS's legacy snapshot is.
- **`check-claude` (C3, dev door, no TS counterpart).** With `PPM_RS_CLAUDE_SDK_HOST=1` it opens a prompt-less query
  with the server's environment, asks `initializationResult` and ends the input.

## Not ported, or different from TS

- **D-a, C13, D-b, D-d**: moved to chat turns by ppm/25 (`docs/design/sdk-host-turns-b.md`); none of them reaches
  the one-shot code any more.
- **Usage, outside the switch's reach:** TS caches the legacy token for a while; Rust reads it each time. The other
  gaps noted here have since been closed: `weeklyScoped` and the per-token 429 cooldown, and (ppm/278) the 403 fallback
  to the rate-limit headers of a one-token message (TS `fetchUsageFromRateLimitHeaders`) that a 1-year
  `claude setup-token` token needs, since it may not read `/api/oauth/usage`.
- **The one-shot's result**: Rust reads usage from the result frame, TS sums the assistant messages' usage. Both
  paths, both switch positions. (A schema that fails, `error_max_structured_output_retries`, is `BAD_JSON` as in TS
  since ppm/26: `claude::ONE_SHOT_BAD_JSON`, and the extension shim retries it once as TS `runWithSchema` does.)
- **Differences at the callers** (the same with the switch on or off): closed on branch `p26-oneshot-callers`
  (ppm/26), so each caller sends what TS sends:
  - journal summary: model `claude-haiku-4-5` (TS `LOGS_AI_MODEL`), `noThinking: true`, 120 s, on the router's next
    account (`claude_one_shot_login`; TS passes no `accountId`, so `resolveAccount` takes `accountSelector.next()`);
  - voice clean-up and learning: `noThinking: true` (TS `voiceHaikuCall`: with thinking on, Haiku spent about 32 s
    thinking and clean-ups timed out); model and account (the router's) were already TS's;
  - git message: model `haiku` (TS `COMMIT_MESSAGE_MODEL`, Claude's alias, not `LOGS_AI_MODEL`), no `noThinking`, on
    the account TS `pickOneShotAccount("claude")` picks (`accounts::claude_one_shot_pick`: the usable account with the
    lowest 5-hour use, then weekly, then the oldest; never the router, whose pick moves the chats' round-robin
    cursor). A refusal is a 502, as TS;
  - extension `ai:complete`: the same `pickOneShotAccount` for Claude and, for Codex, `accounts::codex_one_shot_pick`
    (the named account when not disabled or refused, else `select_one_shot`) with that account's `CODEX_HOME`; an
    `accountId` the extension names is taken when it can serve (an unknown or disabled one is `BAD_REQUEST`, as TS,
    where Rust used to refuse every `accountId`); the answer carries the `accountId` it ran on. The default timeout
    (180 s, 600 s with web search), the schema instructions and the one retry for an answer that does not fit the
    schema were already TS's: the extension host's shim (`scripts/extension-host/completions.ts`) runs TS's own
    `validateAiCompleteRequest`, `extractJson` and `validateJson` before Rust sees the call;
  - a script's `ctx.ai`: `system` only when the script gives one (`ask_request`); with none, the host passes no
    `systemPrompt` and the spawned CLI gets `--system-prompt ""`, which is what the SDK sends for an absent one.

  Also on that branch: with every enabled Codex account signed out, the one-shot pick refuses in TS's words
  (`assertSomeAccountSignedIn`, `codexSignedOutMessage`). Still different: Codex's pick has no daily guard; Rust has no
  Codex daily guard anywhere yet (`docs/gaps.md`, section 2).

## Tests

Unit (12G test runner): `claude_host::a_one_shot_passes_its_prompt_as_a_string_and_a_warm_one_its_prompt_when_taken`
(real host + fake CLI: a cold one-shot's user content is `[{type: "text", text}]`, the warm one's prompt arrives when
taken, argv holds the `=`-form flags of `buildClaudeOneShotOptions`, `systemPrompt` reaches `initialize`),
`sdk_host::one_shot_options_are_ts_build_claude_one_shot_options`, `one_shot_spare::the_key_is_ts_spare_key`,
`proxy::agent::sdk_bridge_tests`, `claude_usage::legacy_login_tests`. Full `ppm-server` run: 2252 passed, the one
failure (argv form) fixed and re-run green; the `ppm-sdk-host` crate green.

Contract suites, binary `2476a9e7`, each run off then on (`PPM_RS_SDK_HOST=0/1`), seconds:

| Suite | off | on |
|---|---|---|
| p15-smart-judge | 1 0 0 0 | 0 0 0 0 |
| p15-smart-approval-core | 3 | 3 |
| p8-voice-parity | 5 5 4 4 | 6 4 4 6 |
| p10-logs-issues | 3 3 4 4 | 3 3 3 3 |
| p10-speech | 2 | 2 |
| p10-jira | 4 | 4 |
| p8-journal | 3 3 | 3 3 |
| p8-group | 3 3 | 3 3 |
| p8-schedules | 88 38 39 46 46 | 38 69 45 46 45 |
| p8-schedule-providers | 8 | 9 |
| p8-org, p5-message | 1, 1 | 1, 1 |
| basic-usage-claude | 1 | 1 |
| p10-proxy | 6 7 6 6 | 6 7 7 7 |
| p15-cli-schedule | 20 | 20 |
| p15-cli-d-usage | 66 | 66 |
| p15-memguard | 10 | 10 |
| p5-chat | 29 | 31 |
| basic-chat-send, basic-chat-fork | 5, 1 | 5, 1 |
| p15-warm-cli | 23 | 24 |
| p10-account-switch | 49 | 49 |
| basic-mcp-auth | 10 | 10 |

All pass both ways except p15-cli-chat, which fails one case (`fork`: Rust adds a `[codex] Codex CLI not found` line to
stderr) off and on alike, and the same on the base binary `6e5ca429`, so it predates this step. p8-schedules ranges
38–88 s in either position: it waits on the scheduler's clock, so its time depends on when the run starts.

Who started each fixture CLI (a watcher reading `/proc` parents, no argv kept), one run each:

| Suite | off: ppm-server | on: SDK host | on: ppm-server |
|---|---|---|---|
| p10-logs-issues | 6 | 6 | 0 |
| p8-voice-parity | 8 | 8 | 0 |
| p10-speech | 5 | 5 | 1 (`claude auth status`, which TS also spawns itself) |
| p10-jira | 3 | 3 | 0 |

With the switch on no Rust one-shot spawns its own CLI. p8-journal, p5-message, p8-group and p8-schedules start no
Rust Claude CLI in either position (TS's side starts its own), and p8-org none at all. p15-smart-judge,
p15-cli-schedule and p15-cli-d-usage run CLI commands with no server, which take the old path in both positions.
