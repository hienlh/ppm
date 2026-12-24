# Known Gotchas

Traps that already cost time. Search by keyword: `grep -n -i <word> docs/known-gotchas.md`. The numbered list below
has one line per gotcha; the details follow under "Gotchas".

## Index

1. Cargo reuses a stale path crate when a synced tree keeps commit-time mtimes
2. A Mac lane retry under the same label reads an old "both lanes busy" and answers exit 75 while its job is queued
3. A 0.28 supervisor that refuses before taking over from 0.27 does not leave 0.27 running: its files are already replaced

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
