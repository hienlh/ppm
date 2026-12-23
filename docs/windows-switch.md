# Switching a Windows machine from PPM 0.27 (TS) to 0.28 (Rust), and back

0.28 has no Windows npm package yet and its takeover of 0.27 is not automatic on Windows
(`supervisor/ts_upgrade.rs` `take_over` does nothing there). This is the manual procedure, in PowerShell, for one
machine. It was written for HIEN-PC (`C:\Users\PC`); change the paths for another account.

What happens to the data is described in `docs/upgrade-from-0.27.md`: the first start of 0.28 builds `ppm-rs.db` from
a copy of `ppm.db`, then renames 0.27's files to `ppm.db.bak-v<schema>-<yyyymmdd>` (+ `-wal`, `-shm`) and
`vault-files.bak-…`. Going back renames them back.

Never run `ppm stop --all` from either build here: it kills every `cloudflared.exe` on the machine, not only PPM's.

## Before you start

- No chat may be mid-turn or waiting on anything in any project: the switch stops every Claude CLI 0.27 started.
- At least 10 GB of free commit (Task Manager → Performance → Memory → Committed).
- The 0.28 install folder is ready and was tried with a scratch `PPM_HOME` on this machine (see "Trial" below).
- Everything below runs as the user, in a fresh PowerShell window, **not** from a PPM terminal or an Assistant shell:
  those inherit `PPM_HOME`, `PPM_INSTANCE_ID` and a working directory owned by the PPM being stopped.

## The install folder

0.28 for Windows is a folder, not an npm install:

```
C:\Users\PC\ppm-rs\
  ppm.exe, ppm-walk.exe           x86_64-pc-windows-gnu build of ppm-server and ppm-walk
  app\, web\                      from the npm package @hienlh/ppm-linux-x64 of the same version (platform-neutral)
  package.json, node_modules\     @anthropic-ai/claude-agent-sdk at the version scripts/npm-packages.ts pins
```

`app\` and `web\` are the same bytes on every platform; only the binaries differ. The SDK host is
`app\scripts\sdk-host\main.js` and is run with Bun, which finds the SDK in `node_modules\` one folder up. Bun must be
1.4.4 or later on Windows (`bun --version`).

**The Claude CLI.** 0.28 runs the `claude` found on `PATH` (or `PPM_RS_CLAUDE_CLI`); 0.27 run from source let the SDK
use the CLI it ships. On HIEN-PC the `claude` on `PATH` is a WinGet install of 2.1.177, too old for the default model:
every chat ended at once with "API Error: 400 Claude Code 2.1.177 does not support this model; version 2.1.280 or newer
is required". Point 0.28 at the CLI the pinned SDK ships, for the user, so the autostart task sees it too:

```powershell
$cli = 'C:\Users\PC\ppm-rs\node_modules\@anthropic-ai\claude-agent-sdk-win32-x64\claude.exe'
& $cli --version                                    # 2.1.357 with SDK 0.3.357
[Environment]::SetEnvironmentVariable('PPM_RS_CLAUDE_CLI', $cli, 'User')
```

(Updating the WinGet CLI instead also works, but changes the `claude` every terminal on the machine runs.)

Building the binaries from a Mac (Homebrew `mingw-w64`, rustc 1.100.1 with the `x86_64-pc-windows-gnu` target):

```sh
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar
cargo +1.100.1 build --locked --profile release-fast -j 4 --target x86_64-pc-windows-gnu -p ppm-server -p ppm-walk
# → target/x86_64-pc-windows-gnu/release-fast/{ppm-server.exe,ppm-walk.exe}
```

`release-fast` (no LTO, 16 codegen units) is what the cross-builds used to set by environment
(`CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16`); a branch older than the profile still needs
those two variables and `--release`.

Not on the PC itself: a native Windows build of ppm-server takes about 14 GB, which the PC does not have to spare
(`docs/release-ci.md`, "Two machines and build speed").

Assembling it (`$v` is the version the binaries were built from):

```powershell
$v = '0.28.0-beta.1'; $dir = 'C:\Users\PC\ppm-rs'
New-Item -ItemType Directory -Force $dir, "$dir\npm" | Out-Null
Set-Location "$dir\npm"; npm pack "@hienlh/ppm-linux-x64@$v"
Set-Location $dir; tar xzf "npm\hienlh-ppm-linux-x64-$v.tgz" --strip-components=1 package/app package/web
# A package.json of its own first: `bun add` in a folder without one installs into the folder above.
[IO.File]::WriteAllText("$dir\package.json", '{"name":"ppm-rs-install","private":true}')
cmd /c "bun add @anthropic-ai/claude-agent-sdk@0.3.357"
Copy-Item <built>\ppm.exe, <built>\ppm-walk.exe $dir
Unblock-File "$dir\ppm.exe", "$dir\ppm-walk.exe"   # downloaded/copied from another machine
& "$dir\ppm.exe" --version
```

## Trial without touching the live PPM

Run 0.28 on a folder of its own and a port of its own. It must not share the Telegram bot (two readers of one bot
take each other's messages, 409), the named tunnel, the Tailscale Service or the autostart task with the live PPM.

```powershell
$env:PPM_HOME = 'D:\ppm-rs-trial\home'
'PPM_RS_HOME','PPM_INSTANCE_ID','PPM_PROFILE','PPM_AI_CHAT','PPM_LIVE_HOME' | % { Remove-Item "env:$_" -EA SilentlyContinue }
# From a shell inside a PPM chat, also drop that chat's own Claude variables (proxy URL, tokens): the trial's Claude
# CLI would otherwise inherit them.
Get-ChildItem env: | ? { $_.Name -match '^(ANTHROPIC|CLAUDE|CLAUDECODE)' } | % { [Environment]::SetEnvironmentVariable($_.Name, $null, 'Process') }
$ppm = 'C:\Users\PC\ppm-rs\ppm.exe'
& $ppm start -p 8090          # supervisor + server; a quick tunnel only (an empty folder has no named tunnel)
& $ppm status
& $ppm stop --kill            # this PPM_HOME only; never --all
```

**Every `ppm.exe` command needs that `PPM_HOME`.** Without it 0.28 works on the real `~/.ppm`, and its first command
imports 0.27's database there. 0.28 now refuses while `status.json` names a live 0.27 (`bun.exe`) server or
supervisor; beta.1 did not check this on Windows, and on HIEN-PC one `ppm.exe chat --help` run without `PPM_HOME`
started an import of the live database, stopped only because `ppm.db` changed during the copy.

Checked this way on HIEN-PC (12/12, beta.1 + the fixes in this branch): supervisor, edge, quick tunnel, server; a
Claude chat running a Bash tool; a ConPTY terminal (`cmd.exe`); PPM Tasks; a script schedule under Bun; a manager
chat filing a card; the supervisor restarting a killed server within 1 s; `ppm.exe __ensure_supervisor__` starting a
new supervisor after the old one was killed and adopting its edge and tunnel; `ppm stop --kill` stopping all of it.

Do **not** start a trial server on a copy of the real data. An imported database carries every schedule (the Slack,
mail, Zoho and prod-issue watches), every watch, the Telegram bot, ntfy and push targets, the Tailscale Service switch
and the PPM-managed Claude and Codex sign-ins; 0.28 has no switch that keeps all of them quiet (`--minimal` still runs
schedules, Jira watchers and the Tailscale re-apply), so a trial would post to real people, steal the bot from the
live PPM, or rotate a token the live PPM still uses. The importer alone can be tried on a snapshot, because a CLI
command imports without starting anything:

```powershell
# A snapshot made by the live PPM (`ppm backup` prints its path); never the live ppm.db.
$env:PPM_HOME = 'D:\ppm-rs-trial\import-home'
New-Item -ItemType Directory -Force $env:PPM_HOME | Out-Null
Copy-Item <snapshot>.db "$env:PPM_HOME\ppm.db"
# The importer decrypts the Claude accounts with account.key ("cannot decrypt Claude account … --source-home").
Copy-Item "$env:USERPROFILE\.ppm\account.key", "$env:USERPROFILE\.ppm\design-share.key" $env:PPM_HOME
& $ppm config get port        # imports: builds ppm-rs.db, renames ppm.db to ppm.db.bak-v<schema>-<date>
Get-Content "$env:PPM_HOME\ppm-rs.db.ts-adopt.json"   # "state": "done"
& $ppm projects list          # the same projects as 0.27's `ppm projects list`
Remove-Item -Recurse -Force $env:PPM_HOME   # a copy of everything, secrets included
```

On HIEN-PC (12/12, a 62 MB v90 snapshot) this took about 1 s and listed the same 14 projects as 0.27. Commands that go
through a server (`ppm manager list`) refuse here while the live 0.27 holds the configured port: that is the guard,
not a failure.

## Switch (0.27 → 0.28)

Set these once; every step uses them.

```powershell
$ppmDir = "$env:USERPROFILE\.ppm"
$rs     = 'C:\Users\PC\ppm-rs'
$keep   = "D:\ppm-switch\$(Get-Date -Format yyyyMMdd-HHmm)"   # what going back needs
New-Item -ItemType Directory -Force $keep | Out-Null
'PPM_HOME','PPM_RS_HOME','PPM_INSTANCE_ID','PPM_PROFILE','PPM_AI_CHAT','PPM_LIVE_HOME' | % { Remove-Item "env:$_" -EA SilentlyContinue }
```

1. **A snapshot of 0.27's database** (0.27 is still running; it writes a verified copy and prints where):

   ```powershell
   ppm backup
   ```

2. **Keep 0.27's autostart**, then disable its task so its watchdog cannot start 0.27 again in the middle:

   ```powershell
   Export-ScheduledTask -TaskName PPM -TaskPath '\' | Out-File "$keep\PPM-task.xml" -Encoding unicode
   Copy-Item "$ppmDir\run-ppm.vbs", "$ppmDir\autostart.json" $keep
   Disable-ScheduledTask -TaskName PPM -TaskPath '\' | Out-Null
   ```

3. **Stop 0.27 completely** (server, supervisor, edge, its tunnel), and check by PID:

   ```powershell
   ppm stop --kill
   $st = Get-Content "$ppmDir\status.json" -Raw | ConvertFrom-Json
   'pid','supervisorPid','edgePid','tunnelPid','shareHostPid','shareHostTunnelPid' | % {
     $p = $st.$_; if ($p -and (Get-Process -Id $p -EA SilentlyContinue)) { "$_ $p STILL RUNNING" } }
   # Any 0.27 mode left for this folder (the dev server on ppm.dev.db is not one of them):
   Get-CimInstance Win32_Process -Filter "Name='bun.exe'" |
     ? { $_.CommandLine -match '__supervise__|__serve__|__edge__|__share_host__|__ensure_supervisor__' } |
     Select ProcessId, CommandLine
   ```

   Stop anything listed with `Stop-Process -Id <pid>`, by PID only. Nothing may hold `ppm.db` open: Windows refuses
   the rename of an open file, and 0.28 refuses to import while `status.json` names a live `bun.exe` server or
   supervisor.

4. **Take 0.27's `ppm` command off the PATH**, by renaming its shims, so no terminal, skill or Assistant shell runs
   0.27 against the folder 0.28 now owns (a 0.27 command writes `ppm.db` directly when it finds no 0.27 server, and
   0.28 then refuses to start with both databases present):

   ```powershell
   $shims = "$env:USERPROFILE\.bun\bin\ppm.exe", "$env:APPDATA\npm\ppm", "$env:APPDATA\npm\ppm.cmd", "$env:APPDATA\npm\ppm.ps1"
   $shims | ? { Test-Path $_ } | % { Rename-Item $_ "$(Split-Path $_ -Leaf).ts-0.27"; $_ } | Set-Content "$keep\shims.txt"
   ```

5. **Put 0.28 on the PATH** (user PATH, first), then open a new PowerShell window and set the variables above again:

   ```powershell
   $user = [Environment]::GetEnvironmentVariable('Path', 'User')
   [Environment]::SetEnvironmentVariable('Path', "$rs;$user", 'User')
   # The Claude CLI the SDK ships (see "The Claude CLI" above), unless the CLI on PATH is 2.1.280 or newer:
   [Environment]::SetEnvironmentVariable('PPM_RS_CLAUDE_CLI', "$rs\node_modules\@anthropic-ai\claude-agent-sdk-win32-x64\claude.exe", 'User')
   # new window:
   (Get-Command ppm).Source   # must be C:\Users\PC\ppm-rs\ppm.exe
   & $env:PPM_RS_CLAUDE_CLI --version
   ```

6. **Import** (the first command does it; nothing is started):

   ```powershell
   ppm config get port
   Get-ChildItem $ppmDir -Name | ? { $_ -match '^ppm(-rs)?\.db|^vault-files' }
   ```

   Expect `ppm-rs.db`, `ppm-rs.db.ts-adopt.json` with `"state": "done"`, `ppm.db.bak-v<schema>-<date>` (+ `-wal`/`-shm`
   when 0.27 left them), and `vault-files.bak-…` beside a new `vault-files`. If it stopped with a reason, nothing was
   renamed before the commit point: fix the reason and run the command again. `ppm.log` has the details.

7. **Start 0.28** on 0.27's port (the imported configuration keeps it: 3214 on HIEN-PC, the `port` in
   `autostart.json`); it reuses the named tunnel's `cloudflared-named.yml` and `named-tunnel.token`. The
   `PPM_RS_CLAUDE_CLI` set under "The install folder" must be in this window's environment (a new window after setting
   it):

   ```powershell
   ppm start
   ppm status
   ```

   Open the PPM address (tunnel, Tailscale, `http://localhost:3214`), sign in with the same token, open a chat, a
   terminal, PPM Tasks; check that Telegram answers.

8. **Autostart for 0.28** (registers the `\PPM` task again to start `ppm.exe` through `run-ppm.js`, a JScript launcher
   that needs no VBScript, priority 5, logon + every 2 minutes, a run stopped after 5 minutes; `run-ppm.vbs` is
   removed):

   ```powershell
   ppm autostart enable
   Get-ScheduledTask -TaskName PPM | Select State
   (Get-Content "$ppmDir\run-ppm.js" -Raw).Contains('ppm-rs\\ppm.exe')   # True (backslashes doubled in JScript)
   ```

## Going back (0.28 → 0.27)

What comes back is 0.27's data as it was at the switch; whatever was done in 0.28 since then is not in it.

```powershell
$ppmDir = "$env:USERPROFILE\.ppm"; $rs = 'C:\Users\PC\ppm-rs'
$keep   = 'D:\ppm-switch\<the folder the switch made>'
'PPM_HOME','PPM_RS_HOME','PPM_INSTANCE_ID','PPM_PROFILE','PPM_AI_CHAT','PPM_LIVE_HOME' | % { Remove-Item "env:$_" -EA SilentlyContinue }

# 1. Stop 0.28 and its autostart.
& "$rs\ppm.exe" autostart disable
& "$rs\ppm.exe" stop --kill
Get-CimInstance Win32_Process -Filter "Name='ppm.exe'" | ? { $_.ExecutablePath -like "$rs\*" } | Select ProcessId, CommandLine
#    Stop anything listed by PID (Stop-Process -Id <pid>).

# 2. Put 0.27's files back. The schema and the UTC date are in the names: a switch at 13:00 on 12/12 in Vietnam
#    is ppm.db.bak-v90-20261212, one before 07:00 is still ...-20261211.
Set-Location $ppmDir
$bak = (Get-ChildItem -Name 'ppm.db.bak-v*' | ? { $_ -notmatch '-(wal|shm)$' } | Sort-Object | Select-Object -Last 1)
$vbak = (Get-ChildItem -Name -Directory 'vault-files.bak-v*' | Sort-Object | Select-Object -Last 1)
"$bak / $vbak"                                    # check these are the backups of this switch
Rename-Item ppm-rs.db ppm-rs.db.after-0.28
'-wal','-shm' | % { if (Test-Path "ppm-rs.db$_") { Rename-Item "ppm-rs.db$_" "ppm-rs.db.after-0.28$_" } }
if ($vbak) { Rename-Item vault-files vault-files.after-0.28; Rename-Item $vbak vault-files }
Rename-Item $bak ppm.db
'-wal','-shm' | % { if (Test-Path "$bak$_") { Rename-Item "$bak$_" "ppm.db$_" } }

# 3. 0.27's command back, 0.28's off the PATH.
Get-Content "$keep\shims.txt" | % { Rename-Item "$_.ts-0.27" (Split-Path $_ -Leaf) }
$user = [Environment]::GetEnvironmentVariable('Path', 'User')
[Environment]::SetEnvironmentVariable('Path', (($user -split ';') | ? { $_ -ne $rs }) -join ';', 'User')
[Environment]::SetEnvironmentVariable('PPM_RS_CLAUDE_CLI', $null, 'User')   # 0.27 never reads it; tidy only

# 4. 0.27's autostart back.
Copy-Item "$keep\run-ppm.vbs", "$keep\autostart.json" $ppmDir -Force
Register-ScheduledTask -TaskName PPM -TaskPath '\' -Xml (Get-Content "$keep\PPM-task.xml" -Raw) -Force | Out-Null
Enable-ScheduledTask -TaskName PPM -TaskPath '\' | Out-Null

# 5. New PowerShell window: start 0.27.
(Get-Command ppm).Source    # C:\Users\PC\.bun\bin\ppm.exe
ppm start
ppm status
```

Rename all three database files back: the `-wal` can hold 0.27's last changes. Things that do not come back: a Claude
or Codex sign-in whose token 0.28 refreshed (0.27 asks to sign in again), and what 0.28 added to search and the session
trace (harmless; 0.27 reads them as its own).

Switching again later: the folder then holds `ppm.db` (0.27's, newer) and `ppm-rs.db.after-0.28`; 0.28 imports
`ppm.db` again under a new backup name. Leaving a `ppm-rs.db` in place makes 0.28 refuse to start until one of the two
is moved aside.

## Installing a newer 0.28 build

A script, a chat or an agent that stops and starts PPM to put a new build in place says why, naming the job and the
card the user approved it on, so the PPM Assistant's restart news can tell the user what happened rather than "PPM was
started":

```powershell
& $rs\ppm.exe stop --kill --reason "upgrade: install build 7d104e6a4 (task ppm/283, card e9bcb482)"
# … swap ppm.exe, web/, app/ …
& $rs\ppm.exe start --reason "upgrade: install build 7d104e6a4 (task ppm/283, card e9bcb482)"
```

A first word that is a start kind (`upgrade`, `manual`, `recycle`, `watchdog`…) sets the kind; anything else is a
manual start with that text. The reason is kept for 5 minutes, for the next server start only. A build older than
`--reason` on `start`/`stop` refuses the option (`unknown option`): check `ppm.exe stop --help` before passing it to a
binary being replaced or rolled back to.

Each binary names the commit it was built from: `GET /api/info` → `build`, `ppm status --runs` and the Assistant's
`ppm_status` (`build`, `server.startReason`), and the restart news (`Version 0.28.0-beta.2 (build 1111aaaa2) →
0.28.0-beta.2 (build 7d104e6a4)`), so a build installed before its version was bumped is still told apart.
