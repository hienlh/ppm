# Upgrading from PPM 0.27 (TS) to 0.28 (Rust), and going back

PPM 0.28 keeps its data in the same folder as 0.26/0.27: `~/.ppm`, or the folder `PPM_HOME` names. It does **not**
use 0.27's database: it has its own (`ppm-rs.db`, or `ppm-rs.<profile>.db` with a profile), built once from a copy
of 0.27's `ppm.db` the first time it starts. 0.27's database is then renamed to a backup and never written again.

## Which machines get 0.28.0, and which version to be on first

| Machine | 0.28.0 |
|---|---|
| macOS (arm64, x64), Linux x64 | Yes. |
| Windows x64 | Yes once the `@hienlh/ppm-win32-x64` package is published with 0.28.0. Until then Windows stays on 0.27.4, and `install.ps1` installs 0.27.4. Switching by hand is in `docs/windows-switch.md`. |
| Linux arm64 | No 0.28 build. It stays on 0.27.4, and `install.sh` installs 0.27.4. Not decided whether to build one. |

0.27.2 and older must go to **0.27.4 first** (press Upgrade, or `bun add -g @hienlh/ppm@0.27.4`), then upgrade to 0.28.
Going straight from 0.27.0–0.27.2 can install the new build beside the running one and restart into the old one, and a
Linux arm64 machine on those versions may install the main package with no binary for it (not yet tested). 0.26 must be on 0.26.52 first
(schema v88). `install.sh` and `install.ps1` refuse the direct jump and say so.

`PPM_RS_HOME` still names a folder only ppm-rs uses (this machine's `~/.ppm-rs`), with the names it always had
(`ppm-rs.db`, `ppm.<profile>.db`). Nothing below happens there.

Only `ppm start` (and the supervisor it starts) moves 0.27's data in (ppm/262). Any other `ppm` command, and any
other process opening the database, in a folder whose data has not moved yet stops with "run `ppm start` to move
your 0.27 data" and changes nothing: no import, no empty database beside `ppm.db`. So a trial binary, a script or a
shell with no `PPM_HOME` never takes over the real `~/.ppm` by accident.

Trying this build from a 0.27 chat: 0.27's Assistant shell sets `PPM_HOME` to the folder 0.27 runs in, so a `ppm`
of this build typed there works on the real `~/.ppm`. Its commands refuse as above; `ppm start` refuses to import
while 0.27 runs ("stop it first"), and once 0.27 is stopped it imports and renames `ppm.db` as below. Set
`PPM_RS_HOME` (or a scratch `PPM_HOME`) to try it without touching 0.27's data.

`PPM_RS_HOME` wins over `PPM_HOME`, and a ppm-rs started with `PPM_RS_HOME` (the `~/.ppm-rs` service) passes it to
every chat and terminal it opens. A scratch run there that sets only `PPM_HOME` therefore still lands in the live
folder. A server started by hand (`__serve__`, or no command at all) now refuses that: when another running PPM holds
the same database in the folder (its `server-endpoint.<db>.<pid>.json` names a live pid), it exits with "refusing to
start: a running PPM … already uses …" and says which variable chose the folder (ppm/271). Only the server the
folder's own supervisor starts may share it; the `ppm` CLI still works there, through the running server.
`PPM_ALLOW_PROD_DB=1` lifts the check, as in TS. For a scratch run set `PPM_RS_HOME` to a new empty folder and `HOME`
to a scratch folder. Test: `tests/packaging/live-home-guard.sh <ppm-server binary>`.

Code: `ppm-server/src/import/adopt.rs` (`storage::ts_adopt`). Test against the real TS builds:
`tests/packaging/ts-adopt-real.sh <ppm-server binary>`.

## How each kind of 0.27 install gets here (ppm/285)

0.27 offers 0.28 only when this machine can install it (0.27.4's check; older 0.27s offer whatever `latest` is). Then:

| 0.27 install | What 0.27's updater does | What starts 0.28 |
|---|---|---|
| npm or bun (`npm i -g`, `bun add -g`), every platform | installs `@hienlh/ppm`, whose platform package holds the binary | 0.27's supervisor runs its entry again: now the package's launcher of this binary |
| compiled binary (`install.sh`, `install.ps1`, in `~/.ppm/bin`) | swaps `ppm[.exe]` and `web/` for the release archive's (`ppm-<os>-<arch>.tar.gz`/`.zip`) | under systemd or launchd, the unit starts the new binary once 0.27 exits; on Windows, the `\PPM` task's watchdog (see below) |

**A Windows binary install.** 0.27 compiled with Bun respawns itself from `process.argv`, whose first word in a
compiled binary is `"bun"`, not its exe, so its respawn fails ("Self-replace failed … keeping this supervisor") and it
goes on running from `ppm.exe.old`, the name its updater gave the binary it replaced. Two paths then reach this
version, whichever comes first:

- 0.27's supervisor restarts its server as `ppm.exe __serve__ …`, which is now this binary. Seeing that its parent is
  that 0.27 (the supervisor `status.json` names, running exactly this `ppm.exe` plus `.old`) and that 0.27's data is not
  moved yet, it starts PPM's watchdog check instead of only refusing (`supervisor/stalled_027_serve_role.rs`).
- Within about 2 minutes the `\PPM` task runs the same watchdog check (`__ensure_supervisor__`).

The check finds that 0.27, proven by its executable being this `ppm.exe` plus `.old` (never by age or folder), logs
it, stops it through a handle pinned to it, and starts this version, which takes over and imports as below. The
restart news then says "Finished the upgrade from PPM 0.27" (`supervisor/stalled_027.rs`).

0.27's own task often cannot help. It runs `wscript run-ppm.vbs`, and VBScript is a Windows feature that new Windows 11
installs no longer have: there wscript stops on "There is no script engine for file extension .vbs" and waits on that
box, and with no time limit that one run makes the task skip every later check. (Where VBScript exists, a failed start
of `ppm.exe` leaves the same box.) This version's first start re-registers the task: it now runs a JScript launcher,
`wscript //B //Nologo //E:JScript run-ppm.js`, which needs no VBScript and never shows a box, with a 5-minute limit on
a run. Every start also looks for a run still stuck on the old `run-ppm.vbs`, at once and then once a minute for 10
minutes, and ends it (only a childless `wscript` on that file running over 2 minutes, never one in its own parent
chain or one that may share its job; `supervisor/stuck_task_run.rs`). If PPM still reports 0.27 a few minutes
after the upgrade (the task disabled, a stuck task and no server restart), restart PPM: sign out of Windows and back
in, or reboot; or run `ppm stop` (`ppm stop --kill` if 0.27 keeps restarting), then `ppm start`, in a new terminal.

**Known 0.27 limit on a new Windows 11.** Without VBScript, 0.27's `\PPM` task never starts PPM, at logon or every 2
minutes, on any install kind. 0.27 is not patched for it: 0.28's task does not depend on VBScript. On such a machine,
a 0.27 kept or put back (see "Going back to 0.27") starts only by hand (`ppm start`). To check a machine: if
`C:\Windows\System32\vbscript.dll` is missing, VBScript is not installed (Settings → System → Optional features →
VBSCRIPT adds it back).

Either way the first start hands over from 0.27's supervisor (it writes its PID into 0.27's `status.json`), waits for
it to exit, stops 0.27's edge, share host and tunnels by PID, and only then imports. On Windows that order matters:
0.27's supervisor and edge keep `ppm.db` open, and Windows will not rename an open file. 0.27's processes are told
apart from this build's by their executable (`bun`, or a Linux binary marked deleted) or, where the path is the same
(a binary install on macOS or Windows), by having started before this process in a folder with no database of this
build yet. A Windows `\PPM` task whose `run-ppm.vbs` still runs 0.27's entry through bun is registered again to run
this binary through `run-ppm.js` (`supervisor/ts_upgrade.rs`, `take_over_ts_autostart`).

A binary install arrives with only `ppm[.exe]` and `web/`. The server fetches the rest in the background: `app/` and
`ppm-walk` from this release's platform package, the Claude Agent SDK and its Claude CLI at the versions the SDK host
pins, and Bun 1.4.4 into `<home>/runtime/` when the `bun` on `PATH` is missing or too old (Windows needs 1.4.4). Each
part is checked against npm's `dist.integrity` or the pinned SHA-256 before it is moved into place; when all are there
the supervisor restarts the server once. Until then a chat says PPM is finishing its install.
`GET /api/upgrade/parts` shows the progress, `POST /api/upgrade/parts/retry` tries again after a failure
(`ppm-server/src/install_parts/`).

### Upgrading 0.28 after that

- **npm or bun on macOS and Linux:** the package manager installs over the running build (`ops/upgrade.rs`).
- **npm or bun on Windows:** the package manager cannot replace the folder a running `ppm.exe` lives in. The
  supervisor hands the install to a copy of itself in `<home>/upgrade/`, stops the edge and exits; the copy waits for
  them, installs, puts the previous version back if that failed, and starts the supervisor again (`ops/pm_upgrade.rs`).
  The public address is down for the length of the install.
- **A release folder** (a binary install after its upgrade, or a folder laid out by hand): the server stages the new
  platform package beside the running build, and the supervisor swaps it in once the server has stopped, keeping the
  previous build in `.upgrade-prev-<id>/`. A new build whose server does not answer its health check within three
  minutes puts the previous one back by itself. `ppm upgrade --rollback` (or `POST /api/upgrade/rollback`) goes back
  by hand; `GET /api/upgrade/previous` names the build it would go back to (`ops/release_upgrade.rs`). The SDK is not
  part of the swap: a release that pins another one fetches it at its first start, as above.

## What the first start does

It runs before anything opens this version's database, and only from `ppm start`: in the command itself (unless 0.27
still runs) and in the supervisor it starts, which first stops 0.27 (logged in `ppm.log`). Every other command
refuses until then, except `ppm stop` and `ppm status` while 0.27 still runs.

1. If `ppm-rs.db` exists, or `ppm.db` does not (a new install), there is nothing to do.
2. If PPM 0.27's server or supervisor still runs (its `status.json`), it stops with "stop it first". The upgrade
   stops 0.27's edge and tunnel before this (`supervisor/ts_upgrade.rs`, ppm/97).
   A test run never gets past this step in the user's real `~/.ppm` (in the account's home as the system has it, not
   `$HOME`, which a test may point elsewhere): under `cargo test`, with `CARGO_MANIFEST_DIR`, `PPM_RS_BINARY` or any
   `PPM_CONTRACT*` set, or from a binary still in cargo's target folder (`target/…`, `CARGO_TARGET_DIR`,
   `~/.cache/ppm-rs-target`), it refuses instead. A copy of the binary elsewhere (the npm package, a release folder)
   is the real thing and is not refused. The same test run does not take over 0.27 either: it leaves 0.27's unit,
   edge and tunnel alone and logs `Not taking over PPM 0.27`.
3. It copies `ppm.db` and `ppm.db-wal` into a private folder `~/.ppm/.ppm-rs.db.importing-<pid>-<random>/`, and stops
   if either changed during the copy. SQLite never opens 0.27's own file: closing a connection to it could
   checkpoint the WAL into it.
4. It checks the copy: `quick_check` must pass, and the schema must be **v88 or later**:

   | Schema | PPM |
   |---|---|
   | v88 | 0.26.52 (the last 0.26 stable) |
   | v89 | 0.27.0 betas |
   | v90 | 0.27.0 |
   | newer | later 0.27.x: read the same way, column by column |

   Older than v88: it stops and asks to update 0.26 to 0.26.52 first. Nothing is changed.
5. It builds `ppm-rs.db` from the copy with the cutover importer, inside that private folder, and checks the result:
   integrity, foreign keys, this version's schema, and the same number of projects as 0.27 had.
6. It hard-links 0.27's vault files into a new vault folder beside it (vault files are written once and never
   changed, so both folders share the same bytes on disk).
7. It writes `ppm-rs.db.ts-adopt.json` (state `publishing`), then moves `ppm-rs.db` into `~/.ppm`. **This is the
   commit point.**
8. It renames 0.27's files to backups, then marks the record `done`:
   - `ppm.db`, `ppm.db-wal`, `ppm.db-shm` → `ppm.db.bak-v<schema>-<yyyymmdd>` (+ `-wal`, `-shm`). The backup keeps
     SQLite's file naming, so `sqlite3 ppm.db.bak-v90-20261222` opens it with its WAL.
   - `vault-files/` → `vault-files.bak-v<schema>-<yyyymmdd>/`, and the hard-linked copy takes its place.
   - When a name is taken (a second upgrade on the same day), `-2`, `-3`… is added.

Failures:
- **Before the commit point** (copy, check, import, verify): the private folder is deleted, nothing is renamed, and
  there is no `ppm-rs.db`. The start stops with the reason. Fix it and start again.
- **After it** (a crash or a failed rename in step 8): the next start finishes step 8. The record holds the size and
  time of 0.27's files when they were copied. If `ppm.db` has changed since then, it stops instead of guessing.
- **`ppm.db` back beside a finished `ppm-rs.db`** (after going back to 0.27 and upgrading again): it stops, says
  which of the two holds the newest data, and gives the commands that move the other aside. See "Both databases after
  going back" below.

## The files 0.27 leaves in `~/.ppm`

| File / folder | 0.28 | Why |
|---|---|---|
| `ppm.db` (+ `-wal`, `-shm`) | imported from a copy, then **renamed** to `ppm.db.bak-v<schema>-<date>` | the way back |
| `ppm.<profile>.db` | the same, only when 0.28 runs with that profile (`ppm-rs.<profile>.db`) | |
| `vault-files/`, `vault-files.<profile>/` | hard-linked into a new folder; 0.27's **renamed** to `vault-files.bak-…` | each build retires the vault files its own database does not name, so they must not share one folder |
| `account.key`, `design-share.key` | reused (only read) | both databases hold values sealed with them |
| `session-trace.db`, `search-index-v3.db`, `query-audit.db`, `memory/` (`index.db`) | reused | same schema in both builds |
| `search-index.db` | ignored | 0.27's previous index; 0.27 still reads it after going back |
| `status.json`, `ppm.pid`, `.server-port`, `.share-host-port`, `.server-stop.<pid>.json` | reused (same names and format) | never run both versions at once |
| `server-endpoint.ppm.db.<pid>.json` | ignored | 0.28 writes `server-endpoint.ppm-rs.db.<pid>.json`; a dead PID's file is skipped |
| `autostart.json`, the `ppm` systemd/launchd unit | taken over by the upgrade (ppm/97) | |
| `ppm.log`, `ppm.log.1`–`.3` | reused: 0.28 appends and rotates the same way | |
| `cloudflared-*.yml`, `cloudflared*.log`, `named-tunnel.token` | reused (same names) | the named tunnel keeps its address |
| `codex-accounts/`, `antigravity-accounts/` | reused; the imported rows keep their paths | a token 0.28 refreshes there is also current for 0.27 |
| `uploads/`, `avatars/`, `card-files/`, `design-shots/`, `assistant/`, `session-baselines/`, `session-turn-grants/`, `memory-embed/`, `memory-pulse/`, `memory-waits.json`, `approval-rules.json`, `android/`, `android-ownership.json`, `logs-issues.json`, `one-shot/`, `claude-mcp-config/` | reused | written once or rebuilt freely |
| `extensions/`, `lsp-servers/`, `whisper/`, `mediamtx/`, `web-browser/`, `remote-desktop/` | reused | installed tools and caches |
| `extension-data/` | reused: the same folder per extension (`__scope__name` for `@scope/name`, 0.27's `extensionDataDirName`) | an extension's data outlives its code, as in 0.27; a folder an earlier ppm-rs made under the raw id (`@scope/name`) is moved to that name once; what it saved through `globalState`/`workspaceState` is in the database and is imported |
| `schedule-runs/ppm/` | ignored | it holds only each script schedule's script file, which 0.28 writes again from its database in `schedule-runs/ppm-rs/` (`ppm-rs.<profile>/`) at every start; a script's `ctx.state` is in the database and is imported |
| `git-discards/`, `session-collab/` | ignored | 0.28 keeps them in its database: the Undo of a 0.27 discard and the session pair counts start over |
| `bot/`, `fake-*`, `restart-check.sh`, `last-restart.log`, `*.tmp` | ignored | |
| new: `ppm-rs.db`, `ppm-rs.db.ts-adopt.json`, `.ppm-rs.db.adopt.lock`, `secrets/`, `sdk-host/`, `specs/`, `ts-handover.json` | 0.28 only | 0.27 never reads them |

Outside the folder: `~/.ppm-backups` holds both builds' snapshots (`ppm-…` and `ppm-rs-…`). Each keeps the vault
files its snapshots name in a pool of its own, because each prunes its pool by its own snapshots: 0.27 in
`vault-files/` (`vault-files.<profile>/`), 0.28 in `vault-files.ppm-rs/` (`vault-files.ppm-rs.<profile>/`). The first
0.28 snapshot links into its pool what earlier ppm-rs snapshots left in `vault-files/`; a restore still looks there
too, and 0.28 never writes or prunes it.

## Going back to 0.27

What you get back is 0.27's data **as it was at the upgrade**. What was done in 0.28 since then is not in it.

Before upgrading at all (ppm/394's e2e, 20/12): on Linux arm64, and from 0.27.0–0.27.3, do not press Upgrade in the app
until those cases are fixed; 0.27.4 on the other platforms is the tested path. Until ppm/419 is fixed, `ppm stop --kill`
run with a scratch `HOME` also stops the real service.

Folders that never existed (no vault files, no `-wal`) are skipped by the commands below.

1. Stop PPM 0.28 (`ppm stop`), and disable its autostart if 0.27 is to be started by hand.
2. In `~/.ppm`, move 0.28's database and vault folder aside, and rename the backups back. For example, after an
   upgrade on 22/12/2026 from a 0.27 build whose schema was v90 (use the number in your own backup's name):

   ```sh
   cd ~/.ppm
   mv ppm-rs.db ppm-rs.db.after-0.28
   [ -e ppm-rs.db-wal ] && mv ppm-rs.db-wal ppm-rs.db.after-0.28-wal
   [ -e ppm-rs.db-shm ] && mv ppm-rs.db-shm ppm-rs.db.after-0.28-shm
   rm -f ts-handover.json
   [ -e vault-files ] && mv vault-files vault-files.after-0.28
   [ -e vault-files.bak-v90-20261222 ] && mv vault-files.bak-v90-20261222 vault-files
   mv ppm.db.bak-v90-20261222 ppm.db
   [ -e ppm.db.bak-v90-20261222-wal ] && mv ppm.db.bak-v90-20261222-wal ppm.db-wal
   [ -e ppm.db.bak-v90-20261222-shm ] && mv ppm.db.bak-v90-20261222-shm ppm.db-shm
   ```

   Move 0.28's database **with its `-wal` and `-shm`**, under the same new name: the `-wal` can hold 0.28's last
   changes, and one left behind would be read into the next import (0.28 now sets such a leftover aside as
   `ppm-rs.db-wal.orphan-<date>` instead of reading it, but moving the three together keeps 0.28's data whole).
   `ts-handover.json` records that 0.28 took over from 0.27; removing it is tidy, and 0.28 runs the takeover again on
   its own once `ppm-rs.db` is gone. Rename all three of 0.27's database files back too: its `-wal` can hold the last
   changes 0.27 made.

   On Windows (PowerShell), in `%USERPROFILE%\.ppm`:

   ```powershell
   cd $env:USERPROFILE\.ppm
   foreach ($s in '', '-wal', '-shm') { if (Test-Path "ppm-rs.db$s") { Rename-Item "ppm-rs.db$s" "ppm-rs.db.after-0.28$s" } }
   Remove-Item ts-handover.json -ErrorAction SilentlyContinue
   if (Test-Path vault-files) { Rename-Item vault-files vault-files.after-0.28 }
   if (Test-Path vault-files.bak-v90-20261222) { Rename-Item vault-files.bak-v90-20261222 vault-files }
   foreach ($s in '', '-wal', '-shm') { if (Test-Path "ppm.db.bak-v90-20261222$s") { Rename-Item "ppm.db.bak-v90-20261222$s" "ppm.db$s" } }
   ```
3. Install 0.27.4 (`bun add -g @hienlh/ppm@0.27.4`, or `npm i -g @hienlh/ppm@0.27.4`) and start it.
4. Run 0.27's `ppm autostart enable` once. 0.28 rewrote the autostart (systemd/launchd unit, or the Windows `\PPM`
   task, which now runs `run-ppm.js`) to run its own binary, at a path the reinstall of 0.27 removes for an npm or bun
   install: until then nothing starts PPM at logon or every 2 minutes (seen on Windows by ppm/394's e2e, 20/12). On a
   Windows without VBScript, 0.27's task does not work even then (see "Known 0.27 limit on a new Windows 11"): start
   0.27 by hand, or stay on 0.28.
5. **Do not press Upgrade afterwards.** While 0.28.0 is the newest stable version, 0.27.4 offers it again on a machine
   that can install it. Pressing Upgrade installs 0.28 and imports 0.27's current `ppm.db` a second time (see
   "Upgrading again after going back"); nothing installs unless you press Upgrade or run `ppm upgrade`.

Things that do not go back:
- **Claude sign-ins.** A Claude account whose token 0.28 refreshed has a refresh token that Anthropic revoked. 0.27
  asks you to sign in again.
- **Search and the session trace** keep what 0.28 added. That is harmless: 0.27 reads them as its own.

`tests/packaging/ts-adopt-real.sh` checks this for v88, v89 and v90: after the way back, TS's own CLI of the same
version reads its project and settings again.

## Upgrading again after going back

The folder now has both `ppm.db` (0.27's, newer) and `ppm-rs.db.after-0.28`. 0.28 sees only `ppm.db`, takes over from
the 0.27 that ran in between (its takeover runs again because `ppm-rs.db` is gone, or because 0.27 started it for the
upgrade), and imports `ppm.db` again, under a new backup name. A `ppm-rs.db-wal`/`-shm` left behind is set aside as
`*.orphan-<date>`, never read into the new database. If `ppm-rs.db` was left in place, see the next section. `ppm start`
typed while 0.27 still runs stops and says to stop 0.27 first (`ppm stop`, or `ppm stop --kill` if it keeps
restarting).

`tests/packaging/ts-adopt-real.sh` and the e2e of ppm/394 (upgrade → way back → upgrade) check this chain.

## Both databases after going back

If the way back left `ppm-rs.db` in place and Upgrade is pressed again, the folder holds both `ppm.db` (0.27's) and
`ppm-rs.db` (0.28's). 0.28 does not pick one for you (ppm/462, the user's decision of 24/12/2026): **PPM, and its
tunnel, stay down until you move one of the two aside.** No data is changed. The 0.27 app shows nothing about it: its
Upgrade request has already answered "success" by then, and its server is gone.

What happens depends on how 0.27 was installed:
- **npm or bun install, or any install under systemd or launchd**: 0.28's supervisor takes over from 0.27 as usual,
  which stops 0.27, its edge and its tunnel (0.27's files are already replaced on disk, so it could not go on running
  anyway), then refuses. Under systemd or launchd the service manager starts it again every few seconds and it refuses
  each time; ppm.log then shows the full refusal once and one short line per retry.
- **Binary install (install.sh, install.ps1) with no service manager**: 0.27's own handover fails, 0.27 keeps its
  supervisor, edge and tunnel, and its attempts to start a server (now 0.28's binary) each print the refusal, then it
  pauses after 10. After the commands below, if `ppm start` says PPM 0.27 is still running, run `ppm stop` (or
  `ppm stop --kill` if it keeps restarting) and `ppm start` again. This path is read from the code, not yet seen in an
  e2e.

Where to read it: every line of the refusal starts with `Not starting:` in `~/.ppm/ppm.log` (`grep "Not starting:"
~/.ppm/ppm.log`), and `ppm start` prints it in full. An agent outside PPM can read either; the PPM Assistant cannot,
since it runs inside the PPM that is down.

The refusal says what is known of which database has the most recent changes. 0.28 compares `ppm.db` with the size
and time it recorded in `ppm-rs.db.ts-adopt.json` when it imported it:

- **`ppm.db` changed since the import** (0.27 was used after going back, the usual case): `ppm.db` has the most recent
  changes, but what was done in 0.28 before going back is only in `ppm-rs.db`. PPM cannot merge the two. To go on with
  0.27's data, move `ppm-rs.db` aside with its `-wal` and `-shm`, then `ppm start`: it imports `ppm.db` again, as in
  "Upgrading again after going back", and the set-aside file keeps 0.28's earlier work.
- **`ppm.db` unchanged since the import** (renamed back but 0.27 never wrote to it): `ppm-rs.db` has everything. The
  commands put `ppm.db` back under its backup name, and 0.28's vault folder back in place when the guide's way back
  swapped it, then `ppm start`.
- **`ppm.db` renamed back without its `-wal`** (`ppm.db.bak-…-wal` still there): it lacks 0.27's last changes before
  the upgrade, which are in `ppm-rs.db`. Nothing tells which is newer.
- **No import record**: nothing tells which is newer. If you used 0.27 last, its `ppm.db` has the most recent changes.

The refusal gives the commands for the machine's own shell. They stop at the first step that fails, check first that
the names they move files to are free (`ppm-rs.db.set-aside-<yyyymmdd>`, then `-2`, `-3`… in local time), and move a
database's `-wal` and `-shm` only after the database itself, so running an older copy of them again moves nothing.
Nothing is deleted; `ts-handover.json` can stay. For example, to go on with 0.27's data on 24/12/2026:

```sh
cd '/home/me/.ppm' && \
[ ! -e ppm-rs.db.set-aside-20261224 ] && [ ! -e ppm-rs.db.set-aside-20261224-wal ] && [ ! -e ppm-rs.db.set-aside-20261224-shm ] && \
mv ppm-rs.db ppm-rs.db.set-aside-20261224 && { [ ! -e ppm-rs.db-wal ] || mv ppm-rs.db-wal ppm-rs.db.set-aside-20261224-wal; } && { [ ! -e ppm-rs.db-shm ] || mv ppm-rs.db-shm ppm-rs.db.set-aside-20261224-shm; } && \
ppm start
```

On Windows (PowerShell, one line):

```powershell
& { $ErrorActionPreference = 'Stop'; Set-Location -LiteralPath 'C:\Users\me\.ppm'; foreach ($n in 'ppm-rs.db.set-aside-20261224', 'ppm-rs.db.set-aside-20261224-wal', 'ppm-rs.db.set-aside-20261224-shm') { if (Test-Path -LiteralPath $n) { throw "$n already exists: nothing was moved" } }; Rename-Item -LiteralPath 'ppm-rs.db' 'ppm-rs.db.set-aside-20261224'; foreach ($s in '-wal', '-shm') { if (Test-Path -LiteralPath "ppm-rs.db$s") { Rename-Item -LiteralPath "ppm-rs.db$s" "ppm-rs.db.set-aside-20261224$s" } }; ppm start }
```

To keep 0.28's data instead, move `ppm.db` (with its `-wal` and `-shm`) aside the same way. If the way back renamed
0.28's vault folder to `vault-files.after-0.28`, also move the `vault-files` now there back to its
`vault-files.bak-v<schema>-<date>` name and rename `vault-files.after-0.28` to `vault-files`.
## No 0.28 build for this machine: PPM goes back to 0.27.4 by itself

0.27.0–0.27.3 offer 0.28 to any machine, including one 0.28 has no build for (Linux arm64 at 0.28.0). npm then
installs the main package and skips the platform package, and the same happens anywhere while the registry has the
main package but not yet the platform package. 0.28's launchers (`bin/ppm.js`, and `src/services/supervisor.ts` /
`src/index.ts`, which 0.27's autostart runs) would have nothing to start.

Instead they call `bin/missing-platform-selfheal.cjs` (source: `scripts/npm-launcher/missing-platform-selfheal.cjs`).
It reinstalls by itself only for a command that starts PPM (`ppm start`, the supervisor's `__supervise__` that 0.27's
units and self-replace run, Windows' `__ensure_supervisor__`) on a machine that already has 0.27 data (`ppm.db` or
`ppm.<profile>.db` in the PPM folder):
- a read-only command (`--version`, `--help`, `status`, `logs`, no argument) prints "0.28 has no build for this machine
  yet. PPM 0.27.4 runs here: npm install -g @hienlh/ppm@0.27.4" (or the bun command) on stderr and exits 0;
  `--version` still prints the installed version on stdout;
- any other command prints the same and "this command did not run", exit 1;
- `ppm start` on a fresh machine (no 0.27 data) prints the same install command, then "ppm init, ppm start", and
  exits 1. Nothing is written there. `scripts/install.sh` already picks 0.27.4 on such a machine.

On an upgrade machine, a start:

1. It installs `@hienlh/ppm@0.27.4` (or the exact version in `PPM_SELFHEAL_VERSION`) with the manager that installed
   this copy, decided as 0.27.3+ decides it: bun's global folder means `bun install -g`, an npm prefix (with npm's
   `ppm` launcher in it) means that prefix's npm with `npm_config_prefix` set.
2. It then runs the same entry of 0.27.4 with the same arguments: `ppm start` stays `ppm start`, and the supervisor
   the autostart unit asked for is 0.27.4's supervisor, so the service comes back as it was.
3. It prints and logs (`[selfheal]` in `ppm.log`) "0.28 has no build for this machine yet; PPM went back to 0.27.4",
   writes `selfheal-0.28.json` in the PPM folder (from, to, method, result), and leaves a `.restart-reason` so
   0.27.4's restart news gives the same reason.

When it is started as the supervisor of 0.27's own upgrade, it first keeps that hand-over waiting: it writes its PID
into `status.json` (0.27.0–0.27.3 kill a replacement that has not done so within 30 s), and under systemd asks for
more start time (`EXTEND_TIMEOUT_USEC`; the 0.27 unit allows 60 s).

The data is not touched: 0.28 never started, so the folder still holds 0.27's `ppm.db`. It does **not** heal, and
prints the way back instead, exiting 1, when:
- 0.28 data exists: `ppm-rs.db` or `ppm-rs.<profile>.db` in the PPM folder or in the real `~/.ppm` (whatever
  `PPM_HOME` says, since the package serves the whole machine), or also `ppm.<profile>.db` in `PPM_RS_HOME` or
  `~/.ppm-rs` (a `PPM_RS_HOME` that is the 0.27 folder itself is read like the PPM folder: 0.27's own `ppm.db` and
  `ppm.<profile>.db` live there).
  Follow "Going back to 0.27" above;
- this copy is not an npm or bun global install, or `PPM_SELFHEAL_VERSION` is not an exact version below 0.28;
- it already went back once from this 0.28 version, whatever came of it (failed, killed half-way, or worked and the
  same version came back without its binary, as with npm's `omit=optional`): one heal per 0.28 version. Delete
  `selfheal-0.28.json` to let it try again, or run the printed command;
- it was started by a heal minutes ago (`PPM_SELFHEAL_FROM`), or a live process holds `selfheal-0.28.lock`.

A refusal is written to `ppm.log` once (systemd repeats it every 3 s; the journal has each one).

If the install is cut off (`systemctl stop`, a reboot), npm may leave the package half-replaced and the marker says
the heal did not finish, so it is not retried: run `npm install -g @hienlh/ppm@0.27.4` (or `bun install -g …`) by
hand, then `ppm start`. A lock left behind is taken over once its process is gone.

Tests: `tests/unit/packaging/missing-platform-selfheal.test.ts` (the decision, npm/bun on Linux and Windows layouts),
and `tests/packaging/npm-selfheal-e2e.sh` (in a container: 0.27.3 presses Upgrade to a 0.28.0 whose platform package
is withheld, and ends on 0.27.4 with its data; then the refusals, for real).
