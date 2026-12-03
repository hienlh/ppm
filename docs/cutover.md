# PPM TypeScript -> Rust Live Cutover Runbook

Cut over live PPM on port **3210** from TypeScript (`ppm.service`, `~/.ppm`) to Rust (`ppm-rs.service`, `~/.ppm-rs`) with zero modification to `~/.ppm` and one-command rollback.

## 1. Key Safety Invariants

- **Never modify `~/.ppm`:** `import-snapshot` reads only a SQLite `.backup` copy and read-only copies of auxiliary files/directories. `~/.ppm` remains intact so rollback restores `ppm.service` directly against the original data.
- **Keep port `3210` (`0.0.0.0:3210`):** Tailscale Serve (`https://ppm.<tailnet>.ts.net`, `svc:ppm -> http://127.0.0.1:3210`), browser bookmarks, Android app, and webhooks keep working without reconfiguration.
- **Always run detached outside `ppm.service`:** Stopping `ppm.service` from a chat or terminal inside `ppm.service`'s cgroup kills the cutover command mid-flight. `scripts/cutover.sh` checks `/proc/self/cgroup` and refuses to run inside `ppm.service` or `ppm-rs.service` unless launched detached via `systemd-run --user --slice=app.slice`.
- **Keep backups and `~/.ppm-rs` on `/home` (Btrfs), never `/tmp` (`tmpfs`/RAM):** `/home` uses Btrfs CoW; copying multi-GB auxiliary directories into `/tmp` would exhaust RAM. `scripts/cutover.sh` refuses `tmpfs` by default.
- **Never print secrets:** The cutover script reads the auth token silently from SQLite and passes it to `curl` on stdin (`curl -K -`), never on the command line or in logs.

## 2. Runtime Decisions & Unit Parity

### Plain systemd (`__serve__ 3210 0.0.0.0`) vs Rust `__supervise__`

Cutover uses **plain systemd** (`scripts/ppm-rs.service`: `Type=simple`, `Restart=on-failure`, `ExecStart=.../ppm-server __serve__ 3210 0.0.0.0`) rather than Rust `__supervise__`:

1. **`Restart=on-failure` conflict with `__supervise__`:** Under systemd (`INVOCATION_ID`), `supervisor/mod.rs` `self_replace()` exits with status `0` expecting `Restart=always`. Under `Restart=on-failure`, exit `0` would leave PPM stopped instead of restarting.
2. **Supervisor hooks are still stubs on this release:** `supervisor/mod.rs` currently wires `NoopMemoryGuardHook`, `NoopProcessRecycleHook`, and `NoopTunnelHook`, so `__supervise__` would add an extra edge-proxy process and hop without active watchdog benefits yet.
3. **Clean lifecycle & logs:** A single `ppm-server` process binds `0.0.0.0:3210` directly, appends stdout/stderr to `~/.ppm-rs/ppm.log` (feeding `/api/logs`), stops cleanly with zero lingering edge process, and upgrades by repointing `~/.local/share/ppm-rs-release/current` + `systemctl --user restart ppm-rs.service`.
4. **Forward-compatible:** `Server::loopback_port()`, `PPM_PUBLIC_PORT`, `NetworkState::with_port(public_port)`, and `notifications::set_port(public_port)` are all wired so switching to `__supervise__` later (with `Restart=always`) works without port mismatches.

If you later opt into Rust `__supervise__` (for 30 s health restarts, stopped-page edge forwarding, or `.supervisor-cmd` hot reloads once the remaining hooks land), change the unit to `Type=notify`, `NotifyAccess=all`, `Restart=always` (required so `SIGUSR1` / `self_replace` exit `0` restarts cleanly), `ExecStart=.../ppm-server __supervise__ 3210 0.0.0.0`, add `Environment=PPM_STDIO_IS_LOG=1` (prevents duplicate stderr echoing on top of `~/.ppm-rs/ppm.log`), and remove `StandardOutput=`/`StandardError=append:`.

### Port `3210` & Internal Callback Port Audit

- Direct `PPM_RS_PORT=3210 ppm-server` is intentionally rejected by `main.rs` (`port % 2 == 0 || [3210, 8080, 8081]`), while `ppm-server __serve__ 3210 0.0.0.0` and `ppm-server __supervise__ 3210 0.0.0.0` allow `3210`.
- All 8 internal loopback callback builders (`assistant/mcp.rs`, `database/mcp/mod.rs`, `design_mcp/mod.rs`, `extensions/catalog.rs`, `extensions/mcp.rs`, `notifications/mod.rs`, `specs/mcp.rs`, `tab_tools/mod.rs`) now resolve the server's actual bound/public port (`3210`) instead of reading `PPM_RS_PORT` and falling back to `8303`.

### `ppm-rs.service` Parity with Live `ppm.service`

Env variable **names** only (never store values in repo files):

| Setting | Live `ppm.service` | Cutover `ppm-rs.service` |
|---|---|---|
| Mode | `Type=notify`, `__supervise__ 3210 0.0.0.0`, `Restart=always` | `Type=simple`, `__serve__ 3210 0.0.0.0`, `Restart=on-failure` |
| `WorkingDirectory` | `%h/.ppm` | `%h/.local/share/ppm-rs-release/current` (required for relative `dist/web`, `scripts/extension-host`, `packages/ext-git-graph`) |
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

### Importer Invocation & Intentionally Skipped Data

`scripts/cutover.sh` invokes:

```bash
PPM_RS_HOME="$HOME/.ppm-rs" "$HOME/.local/share/ppm-rs-release/current/ppm-server" import-snapshot \
  --from "$FINAL_BACKUP" \
  --source-home "$HOME/.ppm" \
  --force \
  --json
```

Pass `--include-large-dbs` to `scripts/cutover.sh` to forward `--include-large-dbs` if you also want `search-index-v3.db` (~1 GB) and `session-trace.db` (~544 MB) snapshotted via `VACUUM INTO`.

- **Exit codes:** `0` on atomic commit + `PRAGMA foreign_key_check` == 0 + read-only copy of keys (`account.key`, `design-share.key`, `0600`), auxiliary dirs (`codex-accounts/`, `antigravity-accounts/`, `memory/`, `avatars/`, `uploads/`, `extensions/`, `extension-data/`, `vault-files/`, etc.), and `query-audit.db`; non-zero rolls back the target DB cleanly without touching `~/.ppm`.
- **Intentionally skipped:**
  - Tables: `turn_usage`, `claude_limit_snapshots`.
  - Obsolete config keys: `ppmbot_migrated`, `smart_approvals`.
  - Large auxiliary DBs unless `--include-large-dbs`: `search-index-v3.db` (rebuilds lazily) and `session-trace.db`.

### Auxiliary Timer Note (`ppm-auto-retrigger.timer`)

`ppm-auto-retrigger.timer` runs `~/.local/share/ppm-deploy/tools/auto-retrigger.ts` every minute (read-only on `~/.ppm/ppm.log` and `~/.ppm/ppm.db`, watching for `[supervisor] Server started`). It is safe during cutover. Once Rust PPM settles, pause or repoint it:

```bash
systemctl --user disable --now ppm-auto-retrigger.timer
```

## 4. Cutover Procedure

### Step A: Prepare Release Symlink & Unit (Non-Disruptive)

```bash
ln -sfn "$HOME/.local/share/ppm-rs-release/<short-sha>" "$HOME/.local/share/ppm-rs-release/current"
mkdir -p -m 700 "$HOME/.ppm-rs" "$HOME/.config/systemd/user"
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

Verify all chats are idle, staging layout is complete, disk is non-tmpfs, and a hot SQLite `.backup` succeeds:

```bash
/home/thawngho/Projects/ppm-rs/scripts/cutover.sh precheck
```

Precheck fails if `/api/chat/sessions/running` reports turns in flight (wait for chats to finish, or pass `--allow-active-chats` only if you explicitly choose to interrupt them).

### Step C: Execute Cutover Detached (Outside `ppm.service`)

```bash
env -u NOTIFY_SOCKET systemd-run --user --slice=app.slice --unit=ppm-cutover \
  --same-dir --collect -- \
  /home/thawngho/Projects/ppm-rs/scripts/cutover.sh cutover \
  --log-file "$HOME/.ppm-backups/cutover-$(date +%Y%m%d-%H%M%S).log"
```

(Or equivalently: `/home/thawngho/Projects/ppm-rs/scripts/cutover.sh cutover --detach`, which wraps the exact `systemd-run` invocation above and prints the journal + log paths.)

Follow progress from a local shell or SSH session:

```bash
journalctl --user -u ppm-cutover.service -f
```

What `cutover` executes:

1. Re-runs pre-checks + pre-stop hot backup (`~/.ppm-backups/ppm-pre-cutover-*.db`, `PRAGMA integrity_check=ok`).
2. Stops and disables `ppm.service`; waits until port `3210` is free.
3. Takes the final quiescent SQLite backup (`~/.ppm-backups/ppm-final-cutover-*.db`, `PRAGMA integrity_check=ok`).
4. Runs `import-snapshot --from <final-backup> --source-home ~/.ppm --force --json` into `~/.ppm-rs` and checks `ppm-rs.db` integrity.
5. Enables and starts `ppm-rs.service`.
6. Runs post-checks (30s bounded timeout):
   - `systemctl --user is-active ppm-rs.service`
   - `GET http://127.0.0.1:3210/api/health` -> HTTP `200`, `status: "running"`
   - Authenticated `GET http://127.0.0.1:3210/api/projects` -> HTTP `200`, valid JSON list
   - `GET http://127.0.0.1:3210/` -> HTTP `200` HTML shell
   - `GET http://127.0.0.1:3210/assets/monaco/vs/loader.js` -> HTTP `200`
   - `tailscale serve status` still proxies `svc:ppm -> http://127.0.0.1:3210` (restores if missing)
7. **Automatic rollback:** if any step after stopping `ppm.service` fails, the script stops & disables `ppm-rs.service`, re-enables & starts `ppm.service` on untouched `~/.ppm`, verifies TS `/api/health` + Tailscale serve, and exits non-zero.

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
