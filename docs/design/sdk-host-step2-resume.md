# SDK host step 2: where work stopped (2026-12-05 ~16:00 +07, PC shutdown)

Branch `sdk-host-step2` from main `49d6e771`, worktree `~/Projects/ppm-rs-sdk-host-step2` (`node_modules` is an
untracked symlink to `../ppm-rs/node_modules`; recreate it if missing). Delete this file before the final commit.

## Done (committed)

- Host: `scripts/sdk-host/transcript-tail.ts` (port of `claude-transcript-tail.ts`, one descriptor, ENOENT retried
  once), `session-worker.ts` answers `session.messages {sessionId, path}` → `{messages, tailStart}`,
  `session.list {dir, limit, offset}` → `{sessions}`, `session.info {sessionId, dir}` → `{info|null}`.
- Review a): `host.rs` reader parses fragmented frames on the blocking pool, holding later frames of the same key.
  Review b): Rust `Interleaver::next_line` and TS `FrameWriter.pump` send a key's queued single-line frames in one
  turn (≤ one PIECE). Tests updated/added in `frames.rs` and `frames.test.ts` (bun: 13 pass).
- `ppm-sdk-host` tests: lib 13 + host_life 9 + `tests/session_ops.rs` 3 (small/bounded/>64 MiB, rename during
  reads, list/info), all green. `CLAUDE_CONFIG_DIR` now passes into the host env.
- ppm-server: `chat/sdk_host.rs` (switch `ai.claude_sdk_host`, read once per process, `PPM_RS_CLAUDE_SDK_HOST=1|0`
  overrides; host on its own runtime, blocking `request`), switch points in `history.rs` (`claude_history`,
  `claude_transcript_title`, `list_project_claude_sessions`), `sessions.rs`, `chat_fork.rs`, `import/chat_sessions.rs`,
  `cli/slice_c/chat_list.rs`, init in `main.rs`. Suite binary built OK at -j 1 (8G): `~/.cache/ppm-rs-step2-bin`
  (head 7f0c9e84; rebuild after any change: `LOCKED_CARGO_JOBS=1 CARGO_INCREMENTAL=0 scripts/locked-cargo.sh build
  ~/.cache/ppm-rs-step2-bin`; -j 4 and -j 8 OOM at 8G).
- Runners: `PPM_RS_SDK_HOST=1` in `run-p1.sh` / `run-p15-cli-chat.sh` binds `scripts/sdk-host` and sets the switch.

## Next

1. Suites, switch off (unset) and on (`PPM_RS_SDK_HOST=1`), each through `ppm-rs-heavy`, odd ports, with
   `PPM_RS_BINARY=~/.cache/ppm-rs-step2-bin/ppm-server PPM_WEB_DIST=~/Projects/ppm-rs/dist/web`:
   `run-p1.sh basic-big-transcripts|basic-chat-reads|basic-chat|basic-chat-search|basic-turns`, `run-p15-cli-chat.sh`.
   Prove the host really ran in the "on" runs (e.g. a `[sdk-host]` line in `/scratch/rust.log`, or a manual scratch
   server check with `ps`).
2. `cargo test -p ppm-server` at 12G under `flock ~/.cache/ppm-rs-12g-test.lock` (new unit test
   `compactions_read_after_a_rename_skip_a_line_cut_by_the_old_offset`), then the corpus diff:
   `PPM_RS_SDK_CORPUS=~/.cache/ppm-rs-sdk-corpus/claude cargo test -p ppm-server corpus_old_rust_vs_sdk_host --
   --ignored --nocapture` (corpus = reflink copy of `~/.claude/projects`, 1243 transcripts, already made).
3. clippy (Linux + windows-gnu target) for ppm-server changes; update `sdk-host-step1.md` or a step-2 doc; report.
