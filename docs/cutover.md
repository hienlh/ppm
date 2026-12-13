# PPM TypeScript -> Rust Live Cutover Runbook

Cut over live PPM on port **3210** from TypeScript (`ppm.service`, `~/.ppm`) to Rust (`ppm-rs.service`, `~/.ppm-rs`) with zero modification to `~/.ppm` and one-command rollback.

## 1. Key Safety Invariants

- **Never modify `~/.ppm`:** Backups open `~/.ppm/ppm.db` strictly read-only (`?mode=ro` + `PRAGMA query_only=ON`), and `import-snapshot` reads only the backup snapshot plus read-only copies of auxiliary files/directories. `~/.ppm` remains intact so rollback restores `ppm.service` directly against the original data.
- **Destination `~/.ppm-rs` must be absent before cutover:** `import-snapshot` builds the complete home offline in `~/.ppm-rs.importing-<pid>-<rand>` under an exclusive `~/.ppm-rs.lock` (`flock`) and publishes it atomically with one `rename()`. `scripts/cutover.sh` refuses to start if `~/.ppm-rs` already exists (before stopping `ppm.service`), leaving any existing directory untouched.
- **Keep port `3210` (`0.0.0.0:3210`):** Tailscale Serve (`https://ppm.<tailnet>.ts.net`, `svc:ppm -> http://127.0.0.1:3210`), browser bookmarks, Android app, and webhooks keep working without reconfiguration.
- **Always run detached outside `ppm.service`:** Stopping `ppm.service` from a chat or terminal inside `ppm.service`'s cgroup kills the cutover command mid-flight. `scripts/cutover.sh` checks `/proc/self/cgroup` and refuses to run inside `ppm.service` or `ppm-rs.service` unless launched detached via `systemd-run --user --slice=app.slice`.
- **No fail-open while `ppm.service` is stopped:** Once Step 1 arms the `EXIT` rollback trap, any unexpected failure (backup error, importer failure, `systemctl daemon-reload` failure, or post-check failure) automatically restores `ppm.service` and verifies `GET /api/health == 200`.
- **Keep backups and `~/.ppm-rs` on `/home` (Btrfs), never `/tmp` (`tmpfs`/RAM):** `/home` uses Btrfs CoW; copying multi-GB auxiliary directories into `/tmp` would exhaust RAM. `scripts/cutover.sh` refuses `tmpfs` by default.
- **Never print secrets:** The cutover script reads the auth token silently from SQLite and passes it to `curl` on stdin (`curl -K -`), never on the command line or in logs.

## 2. Runtime Decisions & Unit Parity

### Plain systemd (`__serve__ 3210 0.0.0.0`) vs Rust `__supervise__`

Cutover uses **plain systemd** (`scripts/ppm-rs.service`: `Type=simple`, `Restart=on-failure`, `ExecStart=.../ppm-server __serve__ 3210 0.0.0.0`) rather than Rust `__supervise__`:

1. **`Restart=on-failure` conflict with `__supervise__`:** Under systemd (`INVOCATION_ID`), `supervisor/mod.rs` `self_replace()` exits with status `0` expecting `Restart=always`. Under `Restart=on-failure`, exit `0` would leave PPM stopped instead of restarting.
2. **`__supervise__` touches the unit and adds processes:** under systemd `run_supervisor` checks, and may rewrite and restart, `ppm.service` (the TypeScript unit kept for rollback), MainPID becomes the supervisor's, and an edge proxy sits in front of every request. (The memory guard, recycle and tunnel hooks, once stubs, are live now.)
3. **Clean lifecycle & logs:** A single `ppm-server` process binds `0.0.0.0:3210` directly, appends stdout/stderr to `~/.ppm-rs/ppm.log` (feeding `/api/logs`), stops cleanly with zero lingering edge process, and upgrades by repointing `~/.local/share/ppm-rs-release/current` + `systemctl --user restart ppm-rs.service`.
4. **Forward-compatible:** `Server::loopback_port()`, `PPM_PUBLIC_PORT`, `NetworkState::with_port(public_port)`, and `notifications::set_port(public_port)` are all wired so switching to `__supervise__` later (with `Restart=always`) works without port mismatches.

**The review address under plain systemd (ppm/256):** without a supervisor the server itself runs the share host worker (`__share_host__`) and its one Cloudflare connector (`network/share_host_serve.rs`), in the unit's cgroup. It does so only in the account's own `~/.ppm-rs` or `~/.ppm` with the default database, not with `--minimal`, and only while it holds `share-host.lock`; `PPM_SHARE_HOST=1` lifts the folder and database rule. PPM's own domain is not served: that connector needs `__supervise__`, and on a shared tunnel its hostname answers an empty 404. Check it with `grep "Share host connector ready" ~/.ppm-rs/ppm.log`, and one `cloudflared` in `systemctl --user status ppm-rs.service`.

If you later opt into Rust `__supervise__` (for 30 s health restarts, stopped-page edge forwarding, or `.supervisor-cmd` hot reloads once the remaining hooks land), change the unit to `Type=notify`, `NotifyAccess=all`, `Restart=always` (required so `SIGUSR1` / `self_replace` exit `0` restarts cleanly), `ExecStart=.../ppm-server __supervise__ 3210 0.0.0.0`, add `Environment=PPM_STDIO_IS_LOG=1` (prevents duplicate stderr echoing on top of `~/.ppm-rs/ppm.log`), and remove `StandardOutput=`/`StandardError=append:`.

### Port `3210` & Internal Callback Port Audit

- Direct `PPM_RS_PORT=3210 ppm-server` is intentionally rejected by `main.rs` (`port % 2 == 0 || [3210, 8080, 8081]`), while `ppm-server __serve__ 3210 0.0.0.0` and `ppm-server __supervise__ 3210 0.0.0.0` allow `3210`.
- All 8 internal loopback callback builders (`assistant/mcp.rs`, `database/mcp/mod.rs`, `design_mcp/mod.rs`, `extensions/catalog.rs`, `extensions/mcp.rs`, `notifications/mod.rs`, `specs/mcp.rs`, `tab_tools/mod.rs`) now resolve the server's actual bound/public port (`3210`) instead of reading `PPM_RS_PORT` and falling back to `8303`.

### `ppm-rs.service` Parity with Live `ppm.service`

Env variable **names** only (never store values in repo files):

| Setting | Live `ppm.service` | Cutover `ppm-rs.service` |
|---|---|---|
| Mode | `Type=notify`, `__supervise__ 3210 0.0.0.0`, `Restart=always` | `Type=simple`, `__serve__ 3210 0.0.0.0`, `Restart=on-failure` |
| `WorkingDirectory` | `%h/.ppm` | `%S/ppm-rs/work` (`~/.local/state/ppm-rs/work`, auto-created `0700` via `StateDirectory=ppm-rs/work`; `app_files.rs` finds `web/`, `app/`, and scripts from `current_exe()` so extensions cannot reach the live release or `~/.ppm-rs`) |
| `LimitCORE` | `0` (via `ppm.service.d/no-coredump.conf`) | `0` (baked into `ppm-rs.service` — prevents multi-GB core dumps freezing the desktop) |
| `PATH` | Set in unit | `%h/.bun/bin:%h/.local/bin:%h/.cargo/bin:/usr/local/bin:/usr/bin:/bin` (finds `bun`, `claude`, `codex`, `agy`, `node`, `git`, `rg`, `sqlite3`, `tailscale`) |
| `PPM_RS_HOME` | n/a | `%h/.ppm-rs` (`UnsetEnvironment=PPM_RS_PORT`) |
| `ANDROID_EMULATOR_ENABLED` | Drop-in `ppm.service.d/android.conf` | Optional drop-in `ppm-rs.service.d/android.conf` (copy if enabled on host) |
| Logs | Supervisor writes `~/.ppm/ppm.log` | `StandardOutput=append:%h/.ppm-rs/ppm.log` & `StandardError=append:%h/.ppm-rs/ppm.log` |

## 3. Staged Release & Importer Details

### Self-Contained Release Directory

Stage releases under `~/.local/share/ppm-rs-release/<short-sha>/` (`chmod 700`) and point `current` at the active build:

```bash
ln -sfn "$HOME/.local/share/ppm-rs-release/<short-sha>" "$HOME/.local/share/ppm-rs-release/current"
```

Required entries checked by `scripts/cutover.sh precheck`:

- `ppm-server` (executable, compiled with the `p15-cutover-ops` port fix and `import-snapshot`)
- `ppm-walk` (executable)
- `dist/web/index.html` and `dist/web/assets/monaco/`
- `scripts/extension-host/` and `packages/ext-git-graph/` (plus `packages/vscode-compat/`, `node_modules/`, `package.json`, `tsconfig.json`, `bun.lock`)
- `app/scripts/sdk-host/main.js` and `node_modules/@anthropic-ai/claude-agent-sdk/` beside it (the pinned Claude Agent SDK the SDK host loads), laid out by `bun scripts/npm-packages.ts --stage --out DIR`, which also starts the staged host once and fails unless it loads the pin; `bun scripts/npm-packages.ts --check-staged DIR` re-checks a folder

### Importer Invocation & Intentionally Skipped Data

`scripts/cutover.sh` requires `$HOME/.ppm-rs` to be **absent** before cutover (do NOT `mkdir ~/.ppm-rs`; if a prior run left one behind, move it aside with `mv ~/.ppm-rs ~/.ppm-rs.prev.$(date +%Y%m%d-%H%M%S)`). It invokes:

```bash
PPM_RS_HOME="$HOME/.ppm-rs" "$HOME/.local/share/ppm-rs-release/current/ppm-server" import-snapshot \
  --from "$FINAL_BACKUP" \
  --source-home "$HOME/.ppm" \
  --json
```

Pass `--include-large-dbs` to `scripts/cutover.sh` to forward `--include-large-dbs` if you also want `search-index-v3.db` (~1 GB) and `session-trace.db` (~544 MB) snapshotted via `VACUUM INTO`.

- **`--from` a live `ppm.db`:** stop PPM 0.27 first. Its `-wal` is copied with it, and a copy whose `PRAGMA quick_check` is not `ok` (written while it was copied) is refused with "Stop PPM 0.27 and run this again"; nothing is changed.
- **Atomic publish & locking:** `import-snapshot` acquires an exclusive lock on `~/.ppm-rs.lock` (`0600`, `flock`), cleans up any stale `~/.ppm-rs.importing-*` left by a killed run, builds the checkpointed DB (`journal_mode=DELETE`), keys (`account.key`, `design-share.key`, `0600`), copied auxiliary directories (`codex-accounts/`, `antigravity-accounts/`, `memory/`, `avatars/`, `uploads/`, `extensions/`, `extension-data/`, `vault-files/`, etc.), and `query-audit.db` inside `~/.ppm-rs.importing-<pid>-<rand>`, fsyncs, and publishes `~/.ppm-rs` with a single atomic `rename()`.
- **Exit codes:** `0` on full atomic publish + `PRAGMA foreign_key_check` == 0; non-zero on existing destination, overlapping paths, invalid schema, missing `account.key`, or any SQL/FK/IO error (only the temp `.importing-*` dir is removed; `~/.ppm` is never modified).
- **Intentionally skipped:**
  - Tables: `turn_usage`, `claude_limit_snapshots`.
  - Obsolete config keys: `ppmbot_migrated`.
  - Large auxiliary DBs unless `--include-large-dbs`: `search-index-v3.db` (rebuilds lazily) and `session-trace.db`.

### Imported Schedules & Missed-Fire Behavior

`ppm-server` starts the scheduler automatically on boot (`main.rs` spawns `schedules::serve`), so **all enabled schedules (`enabled = 1`) imported from TypeScript start firing under Rust immediately after cutover** — no manual re-enable step is required.

What `ppm-rs` (`ppm-server/src/schedules/scheduler.rs`) does on startup for fires missed during the switch:

- **Session schedules (`kind = 'session'`, chat reminders created via `session_schedule_create`):** **Caught up once.** `catch_up()` checks each unpaused (`paused_reason IS NULL`) session schedule whose `next_fire_at <= now`, records a single pending fire (`pending_since`, advancing `next_fire_at` to the next future cron match for recurring schedules or `NULL` for one-shots), and `dispatch::hand_over_pending()` delivers it once the target chat is idle (multiple missed fires coalesce into one, never a backlog queue).
- **Project prompt & script tick schedules (`kind != 'session'`, `mode = 'tick'`):** **Not caught up.** `start()` recalculates `next_fire_at` forward from `now` (`cron::next_fire_at(..., Utc::now())`), so any cron tick missed while PPM was stopped is skipped until its next scheduled match.
- **Always-on script schedules (`mode = 'always-on'`):** Started automatically once boot settling finishes (`always_on::prepare()` + `always_on::sync()`).
- **Stale `running` runs:** Non-script `schedule_runs` rows still marked `running` older than 2 hours are marked `error` (`orphaned: server restart`), and runs older than 30 days are pruned.

If you do not want a specific schedule (for example an always-on watcher or an overdue session reminder) to fire immediately after cutover, pause it in Settings -> Schedules before cutover.

### Auxiliary Timer Note (`ppm-auto-retrigger.timer`)

`ppm-auto-retrigger.timer` runs `~/.local/share/ppm-deploy/tools/auto-retrigger.ts` every minute (read-only on `~/.ppm/ppm.log` and `~/.ppm/ppm.db`, watching for `[supervisor] Server started`). It is safe during cutover. Once Rust PPM settles, pause or repoint it:

```bash
systemctl --user disable --now ppm-auto-retrigger.timer
```

## 4. Cutover Procedure

### Step A: Prepare Release Symlink & Unit (Non-Disruptive)

Leave `$HOME/.ppm-rs` **absent** (do not `mkdir` it). If a prior test directory exists there, move it aside first (`mv "$HOME/.ppm-rs" "$HOME/.ppm-rs.prev.$(date +%Y%m%d-%H%M%S)"`).

```bash
ln -sfn "$HOME/.local/share/ppm-rs-release/<short-sha>" "$HOME/.local/share/ppm-rs-release/current"
mkdir -p "$HOME/.config/systemd/user"
install -m 644 /home/thawngho/Projects/ppm-rs/scripts/ppm-rs.service "$HOME/.config/systemd/user/ppm-rs.service"

# Optional: mirror non-secret Android emulator drop-in if present on this host
if [ -f "$HOME/.config/systemd/user/ppm.service.d/android.conf" ]; then
  mkdir -p "$HOME/.config/systemd/user/ppm-rs.service.d"
  install -m 644 "$HOME/.config/systemd/user/ppm.service.d/android.conf" \
    "$HOME/.config/systemd/user/ppm-rs.service.d/android.conf"
fi

systemctl --user daemon-reload
```

### Step B: Run Pre-Checks (Non-Disruptive)

Verify `$HOME/.ppm-rs` is absent, staging layout is complete, disk is non-tmpfs, active chats are listed, and a read-only hot SQLite backup passes schema + row + integrity validation:

```bash
/home/thawngho/Projects/ppm-rs/scripts/cutover.sh precheck
```

If `/api/chat/sessions/running` reports turns in flight (for example, the manager chat and coder chats running at cutover time), `scripts/cutover.sh` prints the exact sessions that will be cut (`project`, `session`, `phase`) and refuses to proceed unless `--accept-active-chats` is passed explicitly. A valid HTTP `200` JSON inventory is always required (even with `--accept-active-chats`), and `cutover` refreshes the inventory a second time immediately after the hot backup right before stopping `ppm.service`.

### Step C: Execute Cutover Detached (Outside `ppm.service`)

When chats are running and cutting them on purpose is expected, pass `--accept-active-chats` (omit it to require 0 active turns):

```bash
env -u NOTIFY_SOCKET systemd-run --user --slice=app.slice --unit=ppm-cutover \
  --same-dir --collect -- \
  /home/thawngho/Projects/ppm-rs/scripts/cutover.sh cutover \
  --accept-active-chats \
  --log-file "$HOME/.ppm-backups/cutover-$(date +%Y%m%d-%H%M%S).log"
```

(Or equivalently: `/home/thawngho/Projects/ppm-rs/scripts/cutover.sh cutover --detach --accept-active-chats`, which wraps the exact `systemd-run` invocation above and prints the journal + log paths.)

Follow progress from a local shell or SSH session:

```bash
journalctl --user -u ppm-cutover.service -f
```

What `cutover` executes:

1. Re-runs pre-checks (including rejecting an existing `~/.ppm-rs` before stopping TS, requiring a valid active-chat inventory, taking a read-only hot backup `~/.ppm-backups/ppm-pre-cutover-*.db` verified for non-zero SQLite header, `PRAGMA integrity_check=ok`, TS `projects`/`config` schema, and `projects > 0`), then refreshes the active-chat inventory immediately before stopping `ppm.service` so turns started during backup are never cut silently.
2. Arms the `EXIT` rollback trap, stops and disables `ppm.service`, and waits until port `3210` is free.
3. Takes the final quiescent read-only SQLite backup (`~/.ppm-backups/ppm-final-cutover-*.db`) with the same explicit exit-code, non-zero size, header, `integrity_check=ok`, schema, and `projects > 0` validation.
4. Runs `import-snapshot --from <final-backup> --source-home ~/.ppm --json` (no `mkdir`, no `--force`) to publish `~/.ppm-rs` atomically by rename, then validates `~/.ppm-rs/ppm-rs.db` (`integrity_check=ok`, auth token present, `projects > 0`).
5. Runs `systemctl --user daemon-reload` and `systemctl --user enable --now ppm-rs.service`.
6. Runs post-checks (30s bounded timeout):
   - `systemctl --user is-active ppm-rs.service`
   - `GET http://127.0.0.1:3210/api/health` -> HTTP `200`, `status: "running"`
   - Authenticated `GET http://127.0.0.1:3210/api/projects` -> HTTP `200`, non-empty JSON project list
   - `GET http://127.0.0.1:3210/` -> HTTP `200` HTML shell
   - `GET http://127.0.0.1:3210/assets/monaco/vs/loader.js` -> HTTP `200`
   - `tailscale serve status` still proxies `svc:ppm -> http://127.0.0.1:3210` (restores if missing)
7. **Automatic rollback on ANY failure in Steps 2–6:** the `EXIT` rollback guard catches every non-zero exit (including unexpected `set -e` failures such as `systemctl daemon-reload`), stops & disables `ppm-rs.service`, re-enables & starts `ppm.service` on untouched `~/.ppm`, verifies TS `GET /api/health == 200` + Tailscale serve, leaves any partially published `~/.ppm-rs` untouched for inspection, and exits non-zero.

### Step D: Post-Cutover Manual Smoke Checks

1. Open `https://ppm.<tailnet>.ts.net` (and `http://127.0.0.1:3210`) — verify existing auth token unlocks without re-login and project list matches.
2. Open a source file in the editor — verify Monaco loads cleanly (no console 404s).
3. Open **Git Graph** — verify `@ppm/ext-git-graph` activates via Bun extension host (`tail -n 100 ~/.ppm-rs/ppm.log` shows no `RPC timeout` or `8303` connection refused).
4. Start a quick chat turn that calls an MCP tool (e.g. `memory_search` or `open_file`) — confirms internal MCP callbacks hit `127.0.0.1:3210`.
5. Run `tailscale serve status` — confirm `svc:ppm` still proxies `http://127.0.0.1:3210` and other services (`:3291`, `code`) are untouched.
6. Check the Android app connects and lists projects/sessions.

## 5. One-Command Rollback

Because `~/.ppm` is never touched, rolling back takes ~5 seconds:

```bash
env -u NOTIFY_SOCKET systemd-run --user --slice=app.slice --unit=ppm-rollback \
  --same-dir --collect -- \
  /home/thawngho/Projects/ppm-rs/scripts/cutover.sh rollback
```

(Or `/home/thawngho/Projects/ppm-rs/scripts/cutover.sh rollback --detach`.)

This stops and disables `ppm-rs.service`, waits for port `3210` to clear, re-enables and starts `ppm.service` against untouched `~/.ppm`, verifies `GET http://127.0.0.1:3210/api/health` returns `200`, and verifies/restores `tailscale serve --service=svc:ppm --https=443 --bg --yes http://127.0.0.1:3210`.

### Manual Rollback Fallback

If the script is unavailable, run from a terminal outside PPM:

```bash
systemctl --user disable --now ppm-rs.service
systemctl --user enable --now ppm.service
curl -fsS http://127.0.0.1:3210/api/health
tailscale serve status
# If svc:ppm is missing:
# tailscale serve --service=svc:ppm --https=443 --bg --yes http://127.0.0.1:3210
```
