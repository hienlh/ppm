# SDK host: step 3 (`session.fork`, `session.rename`)

Branch `sdk-host-step3` from `14dcb051` (step 2 as approved by review a35c4c05). Plan row: `sdk-host.md` §6, step 3.
Everything new runs only with `ai.claude_sdk_host` on; it is off by default, and with it off fork and rename are
the Rust port, unchanged. As card 996503c4 asks, each call is the SDK call TS makes, with TS's arguments, and
nothing of ppm-rs's own around it: the SDK's error is the answer.

## What was built

- **Host (`scripts/sdk-host/session-worker.ts`).**
  - `session.fork {sessionId, upToMessageId, title?, dir?}` → `{sessionId}`: TS `forkAtMessage` →
    `forkSession(sessionId, {upToMessageId, title, dir})`.
  - `session.rename {sessionId, title, dir?}` → `{}`: TS `sdkRenameSession(id, title, {dir})`.
  - Neither is retried by the Rust client (a fork is not idempotent; design §3).
- **ppm-server, switch points.**

  | Rust | TS (d9655127) |
  |---|---|
  | `basic/chat_fork.rs` `fork_claude_session`: a Claude fork at a message | `POST /chat/sessions/:id/fork` with `messageId`: `forkAtMessage(sourceId, messageId, {title: getSessionTitle(sourceId), dir: projectPath})`; an error is 400 `Cannot fork at message: <msg>` and `log.warn("forkAtMessage failed: …")`. The rows, settings, binding, branch record and edit title after it are the existing Rust code, shared with the switch-off path |
  | `basic/sessions.rs` `rename` | `renameChatSession`: `session_titles` first, then `renameSession(id, title, {dir: projectPath})` unless the chat is Codex's (an error is the route's 500), then the other copies of the title |
  | `schedules/script/chat.rs` `settle` | `chat-bridge.ts:143`: `renameChatSession(id, wanted, project.path)`; a failure is `Schedule <id>: could not name chat <id> "<title>": …` and the chat stays bound under its last title |
  | `collab/create.rs` `name_in_provider` (both `create_session` and the manager create) | `nameInProvider`: after the task is delivered, wait for the turn to be named (`waitForTurnBinding`, 2 min at most, then go on anyway), then `renameSession(id, title, {dir: projectPath})`; a failure is `session=<id> could not be named in claude: …` |
  | `chat/turn_bindings.rs` (new), fed from `chat/socket.rs` where the turn's start is traced | `waitForTurnBinding` / the CLI prompt hook naming the turn |

- **CLI direct mode.** `cli/direct.rs` `oneshot_api` (a CLI write with no server running, run through the real
  router in-process) now reads the switch too. Before, it never did, so step 2's reads in that mode also stayed on
  the Rust port whatever the switch said.
- **Contracts.**
  - `basic-chat-fork.mjs`: a chat compacted between its turns (boundary with `parentUuid: null`, its summary,
    two more turns) is forked whole, after the first answer past the compaction, at the summary, and at an answer
    before it.
  - `basic-chat-fork.mjs`'s `shape()` now renumbers `logicalParentUuid` as it does `uuid`/`parentUuid`; without it
    two correct forks never compare equal. The two forks that copy the boundary are compared file for file only with
    the switch on: the old Rust copy keeps `logicalParentUuid` on the source's id (`docs/deviations.md`, new row).
  - `p15-cli-chat.mjs`: the live servers now get `PPM_RS_CLAUDE_SDK_HOST`. Before, `startLiveServer` built its
    environment from scratch and dropped it, so step 2's "on" p15 run never reached the host on the Rust side.
    With the switch on, `ppm chat rename` of a chat with no transcript is paired with TS through the live servers
    (exit 1, the SDK's `Session <id> not found in project directory for <dir>`); `docs/deviations.md` keeps the row
    for the switch-off default.
  - `ppm-sdk-host/tests/session_ops.rs`: a fork across a compaction (the SDK's file beside its source, the same
    messages up to the cut, the inherited title) and of an unknown message (an error, no file); a rename and a
    rename with no transcript (the SDK's error naming the id, no file created).

## Tests (2026-12-05)

| What | Result |
|---|---|
| `ppm-sdk-host` lib / `host_life` / `session_ops` | 13 / 9 (+1 ignored) / 5, all pass (`session_ops`: the 3 of step 2 and the fork and rename tests) |
| `cargo test -p ppm-server` (12G, card e81fcb01, `RUST_MIN_STACK=16777216`) | 2213 passed, 1 ignored |
| clippy `--no-deps -D warnings` | no lint on a line step 3 changed, Linux (lib + bins) and windows-gnu (`--all-targets`). Linux `--all-targets` is OOM-killed at 8G (the test crate), and 12G is granted for `cargo test` only |

Paired suites against TS d9655127, through `ppm-rs-heavy` on ports 8423/8425, binary
`~/.cache/ppm-rs-step3-bin/ppm-server` (14dcb051 + this change):

| Suite | switch off | switch on |
|---|---|---|
| basic-chat-fork | 38 PASS, 0 FAIL | 40 PASS, 0 FAIL (the two boundary-copy files too) |
| basic-sessions | 142 PASS, 0 FAIL | 142 PASS, 0 FAIL |
| p15-cli-chat | 158 passed, 1 failed (fork: main's red) | 159 passed, 1 failed (the same fork case, byte-identical); the new no-transcript rename passes, which only the host's `renameSession` can make it do |

## Differences from TS

- **Codex children are not named** (`collab/create.rs` `name_in_provider`): TS's `nameInProvider` also calls
  Codex's `setThreadName`. Rust names Claude children only, through the host; Codex has no host op and is outside
  this step.
- **Where the naming wait ends**: TS's `waitForTurnBinding` resolves when the CLI's `UserPromptSubmit` hook names
  the turn. Rust has no such hook until step 5, so `turn_bindings::bound` is called where the turn's start is
  traced, at the CLI's `init` for that turn (`socket.rs`). For a message that opens a turn the two are the same
  moment; either way the rename waits at most two minutes, as in TS.
- **The CLI with the switch on, outside an install**: the host script is `scripts/sdk-host/main.ts` under the
  working directory unless an installed `app/` sits beside the binary (`app_files::root`). A checkout, the suite,
  and a release folder run from its own directory find it; a `ppm` command run from a project folder does not,
  and with the switch on `ppm chat list` (step 2) and every Claude read or write in direct mode (no server) fail
  with "Claude is unavailable". TS imports the SDK in-process and has no such case. The suite's CLI runs from
  project folders, so p15 gives the switch to the live servers only. Step 8 puts the host in `app/`, which removes
  it; until then the switch should not be turned on for a CLI run from elsewhere.

## Pending

- `chat_fork.rs` `fork_prefix` stays for the switch-off path; it goes at step 9 with the switch (plan row 3's
  "Rust removed after").
