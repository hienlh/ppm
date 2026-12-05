# SDK host: step 2 (`session.messages`, `session.info`, `session.list`)

Branch `sdk-host-step2` from main `49d6e771`. Plan row: `sdk-host.md` §6, step 2. Everything new runs only with
`ai.claude_sdk_host` on; it is off by default, and with it off every reader is the Rust port, unchanged.

## What was built

- **Host (`scripts/sdk-host/`).**
  - `transcript-tail.ts` ports PPM's `readSessionMessages` (`src/providers/claude-transcript-tail.ts`, d9655127).
    Above 5 MiB a backward scan finds the newest `compact_boundary` and the records it preserves, and that range
    goes to the SDK as a `sessionStore`. Otherwise the SDK's own `getSessionMessages(sessionId)` runs. One file
    descriptor serves the size, the scan and the read (§2), so a rename between them cannot mix two files. An
    `ENOENT` is retried once.
  - `session-worker.ts` answers, inside the Worker:
    - `session.messages {sessionId, path}` → `{messages, tailStart}`;
    - `session.list {dir?, limit?, offset?}` → `{sessions}` (SDK `listSessions`);
    - `session.info {sessionId, dir?}` → `{info|null}` (SDK `getSessionInfo`).
  - `CLAUDE_CONFIG_DIR` now passes into the host's environment.
- **Review a)** `host.rs`: a frame that arrived in fragments is parsed on the blocking pool. Later frames of the same
  key wait behind it in order, and pings and other keys never wait on a parse.
- **Review b)** `frames.rs` (`Interleaver::next_line`) and `frames.ts` (`FrameWriter.pump`): one turn sends one
  fragment of a big frame, or all of a key's queued single-line frames up to one PIECE. So a small frame waits
  behind at most one fragment.
- **ppm-server.**
  - `chat/sdk_host.rs` holds the switch:
    - `settings.ai.claude_sdk_host == true`, overridden by `PPM_RS_CLAUDE_SDK_HOST=1|0`;
    - read once per process: at server start (`main.rs`, which also starts the host in the background) and in
      CLI commands that read Claude chats (`init_cli`). A CLI host's home is `<PPM dir>/sdk-host-cli/`: inside the
      user's own PPM directory (a fixed path in the shared temporary folder could be created first by another
      account, review a35c4c05), and apart from the server's host home (the PPM directory), so a CLI host never
      sweeps the server's MCP configs.
  - The host runs on a 2-thread runtime of its own. Readers wait on it from blocking code. It is started once per
    process (`start_once`, a lock around the first start): `start_if_on` racing a first request must not start two
    hosts on one home, or the one that stops would sweep the other's live MCP configs (`after_death`).
  - Switch points, each calling with TS's arguments:

    | Rust | TS |
    |---|---|
    | `history.rs` `claude_history` | `getMessages`: an error logs and gives `[]` |
    | `claude_transcript_title` | `getSessionInfoById`, then the `findMissingSessions` title |
    | `list_project_claude_sessions` | `listSessionsByDir`: every SDK page, then `findMissingSessions` |
    | `sessions.rs` (DB rows' title and existence; disk listing) | same |
    | `chat_fork.rs` (root title) | same |
    | `import/chat_sessions.rs` (titles) | same |
    | `cli/slice_c/chat_list.rs` | `ppm chat list` → `listSessions({limit: 50, offset: 0})` |

  - With the switch on, these reads go by path as TS's do, with no nofollow or protected-file check in front.
- **Runners.** `PPM_RS_SDK_HOST=1|0` in `run-p1.sh` and `run-p15-cli-chat.sh` binds `scripts/sdk-host` into the
  scratch and sets the switch.

## Tests (2026-12-05)

| What | Result |
|---|---|
| bun `frames.test.ts` | 13 pass |
| `ppm-sdk-host` lib / `host_life` / `session_ops` | 13 / 9 (+1 ignored) / 3, all pass. `session_ops`: small, bounded (> 5 MiB with a boundary), a > 64 MiB never-compacted chat read whole (2200 messages), a missing transcript → `[]`; 60 reads while the transcript is replaced by rename (redactor-style) more than 20 times → the same full history each time, never an error; list/info with TS's arguments |
| `cargo test -p ppm-server` (12G, card e81fcb01) | 2208 passed, 1 ignored (the corpus diff). Run with `RUST_MIN_STACK=16777216`, see Pending |
| `compactions_read_after_a_rename_skip_a_line_cut_by_the_old_offset` | pass. A stale offset (a rename between the host's answer and `compactions_from`) skips the cut line and reads nothing past the end |
| clippy `--no-deps --all-targets -D warnings`, Linux and windows-gnu | no lint on a line step 2 changed. ppm-server already had ~40 lints elsewhere (79 locations over both targets) |

Paired suites against TS d9655127, through `ppm-rs-heavy` on ports 8423/8425, with the binary
`~/.cache/ppm-rs-step2-bin/ppm-server` (head 7f0c9e84; ppm-server unchanged since):

| Suite | switch off | switch on |
|---|---|---|
| basic-big-transcripts | 60 PASS, 0 FAIL | 60 PASS, 0 FAIL |
| basic-chat-reads | 51 PASS, 0 FAIL | 51 PASS, 0 FAIL |
| basic-chat | 226 PASS, 0 FAIL | 226 PASS, 0 FAIL |
| basic-chat-search | 45 PASS, 0 FAIL | 45 PASS, 0 FAIL |
| basic-turns | 95 PASS, 0 FAIL | 95 PASS, 0 FAIL |
| p15-cli-chat | 158 passed, 1 failed (fork: main's red, see Pending) | 158 passed, 1 failed (the same fork case, byte-identical) |

Proof the host ran in the "on" runs:
- In each basic suite, a process watcher (1 s poll) saw `bun …/sdk-host/main.ts` running as a child of `ppm-server`.
- A CLI host lives only as long as one command, which is shorter than the poll. Instead, the scratch probe shows
  that `ppm chat list` with the switch on goes through the host. Without bun on PATH it prints
  `[WARN] listSessions failed … cannot start the SDK host` and lists nothing; with bun it lists. In the suite, the
  direct `list` cases over Claude transcripts matched TS with nothing extra on stderr.

**Corpus diff** (`corpus_old_rust_vs_sdk_host`, ignored test; read-only reflink copy of `~/.claude/projects`, 1243
transcripts, 16 GB):

- messages: 1242 the same, 1 different;
- titles from the SDK listing: 1221 the same, 2 different;
- 20 not in the SDK listing, 5 of them with a different title.
- Each difference, explained:
  - `317f6e66…` (messages 24 → 573, and one title): the same session id exists in two project folders (TS's
    assistant work dir and ppm-rs's). TS calls `getSessionMessages(id)` with no `dir`, so the SDK reads the other
    folder's copy. That is TS's behaviour, and it only bites when two PPM homes share session ids. **Decided** (anh, card 12be6a8f,
    2026-12-05): keep it exactly as TS; `getSessionMessages` gets no `dir`.
  - `2493eb20…` ("Chat" → "Source RustDesk build trên Mac"): the SDK takes the `ai-title` record, which the old
    reader missed. The host now matches TS.
  - 5 not listed (`244f0443…`, `307df095…`, `67efbe65…`, `e833afa0…`, `3d1621cf…`): each starts with a
    `queue-operation` line whose 512-byte head is a cut-off shared-context block. TS's `findMissingSessions` title
    is "Chat" there, and so is the host's; the old reader read further and found the prompt.

## Pending

- **Main's reds, not from step 2.**
  - `p15-cli-chat` "fork": every fork resolves the Codex CLI (`chat_fork.rs:202`, since e1d77363/e2f006fe), which
    logs `[codex] Codex CLI not found …` on stderr when the scratch has no codex. TS prints nothing.
  - `jsc_json::nesting_is_capped_rather_than_overflowing_the_stack` overflows a debug test thread's 2 MiB stack
    every time. The full run passes with `RUST_MIN_STACK=16 MiB`.
  - ppm-walk and ppm-server have clippy lints outside step 2.
- Review points c) and d) belong to steps 3–4 (`query.open`) and are not touched here.
