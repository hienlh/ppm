# Known Gotchas

Traps that already cost time. Search by keyword: `grep -n -i <word> docs/known-gotchas.md`. The numbered list below
has one line per gotcha; the details follow under "Gotchas".

## Index

1. Cargo reuses a stale path crate when a synced tree keeps commit-time mtimes
2. A Mac lane retry under the same label reads an old "both lanes busy" and answers exit 75 while its job is queued
3. The heavy-job queue (memory guard) sees a job only through a shell call it gates or a process line it knows
4. A 0.28 supervisor that refuses before taking over from 0.27 does not leave 0.27 running: its files are already replaced
5. A chat's `--mcp-config` file exists only while its Claude CLI starts; a Codex thread's PPM tokens are headers, not env

## Gotchas

- **Cargo reuses a stale path crate when a synced tree keeps commit-time mtimes**: cargo decides whether a workspace
  crate needs rebuilding by file mtimes alone. `git archive` stamps every file with its commit's time, and
  `rsync -a` keeps that time. So when a shared build folder (the Mac lanes) syncs a branch whose files are older than
  the last build of a *different* branch, cargo treats the changed files as already built and reuses the other
  branch's output. `ppm-server` escapes because its `build.rs` declares `rerun-if-env-changed=PPM_BUILD_SHA` and every
  job sets a new sha; `ppm-sdk-host` and `ppm-walk` have no `build.rs` and go stale. Seen 23/12/2026: a branch pinning
  Claude Agent SDK 0.3.322 ran a test binary whose `ppm-sdk-host` still expected 0.3.357 from the previous job
  ("the SDK host loaded SDK 0.3.322, not 0.3.357"). A Windows cross exe built the same way can carry the wrong SDK pin
  and refuse the installed SDK at runtime.
  - Sync with `rsync -a --checksum --no-times`: unchanged files keep their mtime (incremental reuse stays), changed
    files get the current time and are rebuilt. `~/ppm-lanes/lane.sh` does this since 23/12/2026.
  - After a sync that kept old mtimes, `cargo clean -p ppm-sdk-host -p ppm-walk` (also with `--target
    x86_64-pc-windows-gnu`) before trusting a result.
  - Release binaries are built in a clean target dir of their own, never a lane's, and the SDK pin inside each built
    binary is checked before it ships (`strings <bin> | grep 0.3.3`).
- **A Mac lane retry under the same label reads an old "both lanes busy" and answers exit 75 while its job is
  queued**: `lane.sh run --detach` starts the job with `nohup`, waits 4 s, then greps `~/.ppm-lane-run-<label>.log` for
  "both lanes busy". That log is appended to and never cleared, so once one attempt under a label found both lanes
  busy, every later attempt with the same label answers "both lanes busy" (exit 75) even when its own job got a lane or
  is waiting for one. A retry loop then queues duplicates. Seen 23/12/2026 (ppm/444): two "busy" retries of one commit
  had both queued, ran on both lanes (one ahead of another chat's turn), and one hit its step limit while the Mac was
  asleep. `lane-send.ps1` names the label `<sha>-<mode>` by default, so its retries share the trap.
  - Before a retry, read `lane.sh status` (or `<lane>/status.txt`): if a lane already shows your label, it is queued or
    running; do not send again.
  - Give each attempt its own label, or remove `~/.ppm-lane-run-<label>.log` before sending.
  - Calling `lane.sh run` directly (not through `lane-send.ps1`) behaves the same.
- **The heavy-job queue (memory guard) sees a job only through a shell call it gates or a process line it knows**:
  `memory_guard/heavy_queue.rs` holds memory for each heavy job by its estimate (`heavy_kind.rs`) and runs at most
  `ai.heavy_max_parallel` (1 by default, 0 = no limit) at once, machine-wide. Seen 24/12/2026 (ppm/467): two type checks, vitest and
  Whisper ran together because a hook's `tsc`, a Python model run and Codex's commands passed no gate.
  - A command is classified by its words (`heavy_gate::is_heavy_command`) and, in the gate, with its folder
    (`heavy_job_for`): `git commit`/`push`… read the repo's hooks (`heavy_git_hooks.rs`), `python x.py` reads the
    script's imports (`heavy_python_ml.rs`). Anything that hides the job (a script that runs `npm test`, a wrapper the
    words do not show) is seen only once its process runs, through `heavy_process_kind`.
  - `ai.heavy_queue_enabled` false ("Queue heavy jobs" in Settings → AI Provider) stops the waiting and the limit only:
    under `ai.memory_block_free_gb` a heavy command, or a git command whose hook runs one, is still refused. Its jobs
    hold no lease, so `heavy_queue` lists them as outside processes. `ai.heavy_gate_enabled` and `ai.heavy_jobs_max` are
    what an older build wrote (any chat could write them then): never read or written, so a machine that kept them still
    queues one job at a time. Never give either new key a default in `chat/prepare.rs` `config()`:
    a save writes that whole value back and would replace what the user had.
  - Codex commands are gated only in Bypass, where the machine guard brings them to PPM (`codex_guard_only`); in other
    modes they are not held (Claude's are, after the card).
  - Claude's `tool_result` of a `run_in_background` command comes at once: its lease waits for the task's end
    (`task_notification`). Every other lease of a chat goes when its turn ends (Claude's `result`, Codex's
    `turn/completed`, interrupted turns included, with or without a result for the call), else with the chat loop
    (`SessionLeases`) or after 2 hours.
  - An AI chat cannot change `ai.memory_block_free_gb`, `ai.heavy_max_parallel` or `ai.heavy_queue_enabled` at all, raising included: its `ppm`
    carries the chat's own token (`PPM_CHAT_TOKEN`), which the settings routes refuse with a 403, and a shell marked
    `PPM_AI_CHAT=1` without that token gets no credential (`cli/ai_chat_shell.rs`). Only the user changes them, in
    Settings → AI Provider ("Hold heavy commands under (GB)", the heavy-job queue switch and "Heavy jobs at once"), or through the Assistant's card. A request with the
    user's token and `X-PPM-AI-Chat: 1` is still refused a lowered floor (`memory_guard::config::lowered_floor_refusal`).
    Both marks come from `Server::chat_child_env`; a chat could drop them, so the machine guard
    (`machine_guard/memory_bypass.rs`) refuses commands that change or unset `PPM_AI_CHAT` or `PPM_CHAT_TOKEN`, run
    `ppm` under `env -i` (`ppm config|ai` under `sudo` too), or write the guard's keys straight to `/api/settings`.
    Text-based: a script that hides all of this is not seen.
  - Each release writes `heavy-gate released … estimate=… lowest …` to ppm.log: tune the estimates from those lines.
  - A lease claims every heavy process of its family (JS tools, Python, cargo, JVM/.NET, docker) first seen since it
    was given, so a job's shell wrapper, `.cmd` shim or the jest a package script starts is not counted again. The
    price: a terminal's job of the same family started while a lease is held is taken for that lease's.
  - In Bypass, a call that Bypass's hard-limit hook stops on a card is not gated by the `heavy-gate` hook; the gate
    runs once the card is approved, so a pending card never holds the machine's slot.
- **A 0.28 supervisor that refuses before taking over from 0.27 does not leave 0.27 running: its files are already
  replaced**: when 0.27's Upgrade starts the 0.28 supervisor, npm/bun (or `install.sh`) has already replaced 0.27's
  package or binary on disk, and 0.27 has stopped its own server for the handoff. If 0.28 exits before writing
  `supervisorPid` (`ts_upgrade::hand_off`), 0.27.4's `selfReplace` logs "Self-replace failed … keeping this
  supervisor" and restarts its server from what is now on disk: `bun run <pkg>/src/server/index.ts` (not in the 0.28
  package: "Module not found") or `<exe> __serve__` (now 0.28's binary, which refuses the same way). It retries 10
  times and gives up: the edge and tunnel stay, the web is down, and nothing is in the 0.27 app (its Upgrade request
  already answered "success"). Seen by ppm/394's e2e (F1) and weighed again for ppm/462 (24/12/2026).
  - Any check that should refuse an upgrade from 0.27 cannot keep 0.27 alive by refusing early. It can only take over
    (so 0.27 exits cleanly) and then refuse with what to do, as the both-databases refusal in `import/adopt.rs` does.
  - Under systemd or launchd 0.27 exits for the restart anyway, so the order does not matter there.
- **A chat's `--mcp-config` file exists only while its Claude CLI starts; a Codex thread's PPM tokens are headers, not
  env**: PPM's MCP tokens (tab tools, sessions/specs, database, design, extension, Assistant) are written to
  `<PPM dir>/claude-cli-mcp/cli-*/mcp.json` just before a CLI is spawned and removed once it answers `initialize`
  (`mcp_handoff.rs`); a retry writes the same path again. Anything that wants a chat's servers after the start must read
  the access's `config()` (as `claude_spawn::host_options` does), never the file. Codex gets each server's token as
  `http_headers` in the thread config; no `PPM_*_MCP_TOKEN` is set on the app-server, whose env every thread shell
  inherits. Why not `${VAR}` in the file: the pinned CLI (0.3.357) does expand it (spike 27/12/2026), but the variable
  would then sit in the CLI's env, which its Bash and PowerShell children inherit, and a shell could call PPM's MCP
  servers directly. A CLI pin that read its `--mcp-config` files after answering `initialize` would break every chat
  start: re-check with the fake in `mcp_handoff_tests.rs` and a real chat after a CLI bump.
