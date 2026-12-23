# Known Gotchas

Traps that already cost time. Search by keyword: `grep -n -i <word> docs/known-gotchas.md`. The numbered list below
has one line per gotcha; the details follow under "Gotchas".

## Index

1. Cargo reuses a stale path crate when a synced tree keeps commit-time mtimes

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
