# ppm-server

## Data folder and scratch runs

- The data folder is `PPM_RS_HOME`, else `PPM_HOME`, else `~/.ppm` (`storage::resolve_data_home`). `PPM_RS_HOME`
  wins when both are set.
- A live ppm-rs started with `PPM_RS_HOME=~/.ppm-rs` (the launchd plist or systemd unit) passes it to every chat and
  terminal it opens. So in a PPM chat, `PPM_HOME=$(mktemp -d)` alone does **not** isolate a run: it lands in the live
  folder. That happened on the Mac on 13/12/2026.
- For any scratch run or test, set both: `PPM_RS_HOME=<scratch>/ppm-rs` (a new folder, not equal to `HOME`, not
  reached through a symlink: use `/private/tmp` on macOS) and `HOME=<scratch>`, so the real `~/.claude` and `~/.codex`
  stay out of it too.
- `live_home_guard.rs` enforces it, like TS's `prod-db-guard.ts`:
  - A server not started by the folder's own supervisor (`__serve__ <port>` by hand, or the bare scratch server)
    refuses a database another running server holds. The message names the variable that chose the folder.
  - Under `cargo test`, a data folder taken from the environment must be a scratch one the run named. The account's
    real `~/.ppm`, `~/.ppm-rs` and `PPM_LIVE_HOME` are refused.
  - `PPM_ALLOW_PROD_DB=1` lifts both. Set it only when reaching the live folder is the goal.
- The `ppm` CLI is not refused: with a live server it goes through that server.
- Check: `tests/packaging/live-home-guard.sh <ppm-server binary>`.
