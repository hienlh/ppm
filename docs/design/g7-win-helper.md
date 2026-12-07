# G7: Windows Remote Desktop headless helper (ppm/33)

TS spec: `src/services/remote-desktop/win32-helper/` (17 files, 1,850 L) at `~/Projects/ppm` local/test 62e0cb35c,
plus its callers `remote-desktop-win32-host.ts` (the Windows checklist rows), `remote-desktop-requirements.ts`
(`runHostAction`), `remote-desktop-session.ts` (display lease, startup sweep) and `routes/remote-desktop.ts`.

Branch `p33-win-rd-helper` from main 2df5a5c5, worktree `~/Projects/ppm-rs-p33`.

## What Rust has today

- `host.rs` `run_host_action`: `reattach` / `display-on` always answer "The headless helper is not set up for this
  Windows user."; `HeadlessHelperState` answers a fixed "not installed" status, an empty rescue, and `start_job`
  records a "running" job that never ends (nothing is staged or elevated).
- `win32_session_row.rs` (the session row's text) exists but nothing calls it: on win32 the capabilities carry no
  `win-session` / `win-display` row at all, so the UI never offers "Bring session back" or "Turn on virtual display".
  TS builds both rows from the helper status (`windowsHostRequirements`), so wiring them is part of G7.
- No display lease, no startup sweep.

## File map

New module `ppm-server/src/remote_desktop/win32_helper/`:

| Rust | TS | Notes |
|---|---|---|
| `paths.rs` | `helper-paths.ts` | versions 3/2, actions, task folder `\PPM-RemoteDesktop\`, rate limits, exe paths from `SystemRoot`, install paths from `ProgramFiles`, staging = `<ppm dir>/remote-desktop-helper` |
| `ps_text.rs` | `powershell-text.ts`, `helper-json.ts` | `ps_quote` (U+2018–201B doubled), `encode_powershell` (UTF-16LE base64), `is_user_sid`, `parse_whoami_user_csv`, `is_ascii`, BOM-tolerant JSON |
| `scripts.rs` + `ps/*.ps1` | `install-script.ts`, `helper-script.ts`, `rescue-script.ts`, `rate-limit-script.ts`, `vdd-catalog.ts`, `vdd-scripts.ts`, `virtual-display-safety-script.ts` | every generated text: helper/install/uninstall/bootstrap/launcher, Confirm/Rescue, rescue window, rate limit, VDD steps, safety rule; exit codes 0/10/20/1223, SDDLs, pinned driver 25.7.23. The PowerShell lives in 21 templates (`ps/*.ps1`, `%%NAME%%` placeholders) cut from TS's evaluated output; `fill()` asserts every placeholder is filled and every value used |
| `plan.rs` | `helper-install-plan.ts` | the helper's actions in order; prepare (download the pinned zip) is `service.rs` `prepare` |
| `system.rs` | `helper-system.ts` | `HelperSystem` trait: run (async, own kill timer), read/write/exists, download (`speech::install::download_verified`, curl), now, sleep; real impl + a fake for tests |
| `service.rs` | `helper-service.ts` | status (5 s cache, whoami SID cache, `schtasks /query` per PPM task), install/uninstall job, one-at-a-time `run_action`, 60 s answer wait, 3 min late watch, `PENDING_MESSAGE`; replaces `HeadlessHelperState` |
| `rescue_notice.rs` | `rescue-notice.ts` | `rescue_notice_from` (pure), rescue state read |
| `lease.rs` | `virtual-display-lease.ts` | holders, idle 2 min / grace 30 s / retry 10 min, marker file, late DisplayOn adoption, startup sweep |
| `display_mode.rs` | `virtual-display-mode.ts` | `choose_virtual_display_mode` (pure) + `#[cfg(windows)]` user32 FFI (`EnumDisplayDevicesW`, `EnumDisplaySettingsW`, `ChangeDisplaySettingsExW`, flags 0) |
| `monitor_count.rs` | `hardware-monitor-count.ts` | the helper's own PowerShell definition, 30 s cache |

Existing files changed:

- `remote_desktop/win32_host.rs` (new) ← `remote-desktop-win32-host.ts`: `snapshot_windows_host`, `is_fallback_screen`,
  `windows_host_requirements` over a `WindowsHostApi` trait (session, displays, helper, virtual display attached,
  hardware monitors), using the existing `win32_session_row.rs`.
- `host.rs`: `build_capabilities_for_platform` appends those rows on win32; `run_host_action` → `service.run_action("Reattach")`
  / `lease.turn_on()`; `HeadlessHelperState` removed.
- `mod.rs`: routes call the service (status, rescue `{armed, notice}`, confirm, install/uninstall → 202 job).
- `session.rs`: acquire the lease at session start on win32, release on close (and on a failed start);
  server start runs the startup sweep on win32.

The generated PowerShell must be byte-identical to TS: the scripts are what Windows runs and what the hash pins.

## Tests

### Linux (pure, contract)

1. **Golden scripts**: `tests/contracts/win-helper-trace.ts` runs the pinned TS builders with a fixed SID and fixed
   staged payloads and prints every generated text and constant (`helper.ps1`, `install.ps1`, `uninstall.ps1`, the
   bootstrap, the launcher, the VDD install/uninstall steps, `HARDWARE_MONITOR_QUERY`, SDDLs, messages, versions).
   `tests/contracts/win-helper-traces/scripts.golden.json`; a Rust unit test rebuilds each text and compares bytes.
   Red first: the test lands before the builders.
2. **Service with a fake Windows** (port of `fake-windows-helper-system.ts` and the cases of
   `remote-desktop-headless-helper.test.ts` + `-helper-slow-task.test.ts`): install stages + hashes + elevates once;
   download failure asks for no elevation; declined prompt (1223), payload changed (10), install failed (20 + its
   message); status usable / other user / v2 outdated-but-usable / v1 too old / no version; only PPM's tasks queried;
   reattach runs exactly `schtasks /run /tn \PPM-RemoteDesktop\Reattach`; refusal passed on; stale answer ignored and
   pending after the wait; late answer picked up and a late DisplayOn adopted by the lease; not set up → no run;
   no way to start Rescue; rescue state + notice.
3. **Lease, rescue notice, monitor count, mode choice**: ports of `win32-virtual-display.test.ts` (lease and mode
   parts), `win32-rescue-notice.test.ts`, `hardware-monitor-count.test.ts`.
4. **Windows rows**: snapshot/rows with a fake `WindowsHostApi` (fallback screen, disconnected → session row only,
   no display with/without the virtual display).
5. Paired suite `p10-remote-desktop` (off and on): Linux answers of the helper routes stay as TS's.

All of 2–4 are unit tests inside `ppm-server` (a bin crate), so they run only under `cargo test -p ppm-server`,
which needs 12G (card 396f256b).

### Windows VM only (`~/vms/win11-ppm`, SSH 127.0.0.1:2222)

What cannot be faked: Task Scheduler, UAC, `tscon`, pnputil/the driver, PowerShell 5.1 parsing, user32 modes.

1. The generated scripts parse in Windows PowerShell 5.1 and the C# (`PpmWts`, `PpmRootDevice`) compiles
   (the TS `win32-helper-scripts.test.ts` Windows block, run on the Rust output).
2. TS's own PowerShell behaviour tests (`win32-helper-safety-behaviour.test.ts`, mocked Windows calls) run against the
   Rust-generated pieces: same outcomes.
3. End to end through the real Rust server (a `x86_64-pc-windows-gnu` build, scratch `PPM_HOME`, odd port, started as
   the VM's interactive user, unelevated, like PPM on a real PC): status → install (real UAC elevation, real task
   registration with the SDDLs, driver downloaded, verified, added, left disabled) → status usable; RDP into the VM,
   disconnect, `reattach` brings the session to the console; `display-on` → driver device enabled and mode 1920x1080,
   lease turns it off; Confirm/Rescue; uninstall removes tasks, folder and driver. Commands and results recorded here.
   Snapshot of the VM disk before the install if the storage allows it.

Cross build: `LOCKED_CARGO_TARGET=x86_64-pc-windows-gnu CARGO_TARGET_DIR=~/.cache/ppm-rs-target-p33-win
LOCKED_CARGO_JOBS=1 scripts/locked-cargo.sh build <dir>` (the mode added on this branch), 8G was enough.

## Results

### VM setup (2026-12-07)

- Snapshot before anything: `cp --reflink=always storage/data.img storage/data.img.pre-g7` (+ `windows.vars`), VM stopped.
  Restored from it once, after the host rebooted mid-install (08:06).
- The VM had UAC off (`EnableLUA=0`), under which every process of an administrator runs elevated, so "PPM is never
  elevated" could not show. Turned on with `EnableLUA=1`, `ConsentPromptBehaviorAdmin=0` (elevate without a prompt:
  `Start-Process -Verb RunAs` still goes through UAC, nobody is there to click), VM only.
- Things are started in the console session, unelevated, through a scheduled task with `-LogonType Interactive
  -RunLevel Limited` (`run-interactive.ps1`): `whoami /groups` there reads `Medium Mandatory Level`. Over SSH the
  shell is elevated and in session 0.

### TS's Windows-only tests on the VM (scripts byte-identical to Rust's, by the golden test)

TS local/test 62e0cb35c (`git archive`), bun 1.3.12:
`bun test tests/unit/services/remote-desktop/win32-helper-scripts.test.ts tests/unit/services/remote-desktop/win32-helper-safety-behaviour.test.ts`
→ over SSH 56 pass, 1 fail: "the session lookup finds this user's own session" expected the SSH shell's session 0 among
the PPM user's sessions ([1]); run again in the console session, unelevated (`-t "session lookup"`): pass. So the
generated scripts parse in Windows PowerShell 5.1.26100, the device-creation C# compiles, the WTS lookup finds the
user's own session, and every PowerShell behaviour case (DisplayOff rule, safety net order, Confirm/Rescue,
install/uninstall rule, rate limits) holds.

### Linux

- `cargo test -p ppm-server` at 12G (`scripts/locked-cargo-12g.sh test`, `env -u PPM_RS_CLAUDE_SDK_HOST`,
  `RUST_MIN_STACK=16777216`): **2374 passed, 0 failed, 1 ignored**, no warnings. The new tests: 27 in
  `win32_helper/tests.rs` (golden scripts, constants and pure helpers against TS; the service against a pretend Windows;
  the lease; the rescue notice; the monitor count; the checklist buttons), 5 in `win32_host.rs` (the rows), 1 in
  `host.rs` (`win32_rows_follow_ffmpeg_and_gate_video`).
- Red without the fix, measured with five mutations at once (rows not appended, `run_host_action` back to its fixed
  answer, lease never scheduling the grace turn-off, a disconnected session's monitors read, one byte of
  `ps/helper.ps1`): 6 tests fail (`every_generated_script_is_byte_identical_to_ts`,
  `install_stages_the_scripts_elevates_once_and_pins_them_by_hash`, `stays_on_while_any_session_runs_…`,
  `the_checklist_buttons_run_the_helper_and_the_lease`, `rows_for_each_session_state`,
  `win32_rows_follow_ffmpeg_and_gate_video`).
- `locked-cargo.sh build` at 8G, `-j 1`: builds, only the warning main already has (`schedules/run.rs`).
- Paired suite `p10-remote-desktop` (`run-on-private-ports.sh`), SDK host off and on: 75 + 8 + 6 pass, 0 fail each.

### End to end on the VM, through the Rust server

The `x86_64-pc-windows-gnu` debug build (sha256 `6372a8ac…`; the final tree differs from it only by dead-code
attributes and one unused function removed), scratch `PPM_RS_HOME=C:\Users\ppm\g7rs\home` (the Rust server reads
`PPM_RS_HOME`, not `PPM_HOME`), `__serve__ 8193 127.0.0.1`, started in the console session at Medium integrity. Every
call is the HTTP API with the server's token; logs in `~/.cache/ppm-rs-p33-logs/vm-*.log`.

| Step | Result |
|---|---|
| status before | `supported:true, installed:false`; rescue `{armed:null, notice:null}`; rows `win-session` + `win-display`, no button |
| `POST /headless-helper/install` | 202, job `done` / "Done.": one elevation through UAC, driver downloaded and checked against the pinned hash, 5 tasks in `\PPM-RemoteDesktop\`, folder ACL SYSTEM/Administrators full + Users read, `install-result.json` "Installed.", device added and left off (the console has the QEMU monitor). status `usable:true, version:3, virtualDisplay:true` |
| | Windows stopped the driver step on its own "Would you like to install this device software? Publisher: SignPath Foundation" dialog (`pnpui.dll,InstallSecurityPromptRunDllW`) until someone pressed Install (done through the VM's noVNC). TS's installer is the same bytes, so a real PC asks the same of the person setting it up; not a Rust difference |
| `POST /requirements/win-display/display-on` | `{ok:true, "The virtual display is on."}` in 4 s; device OK; `virtual display mode \\.\DISPLAY3 -> 1920x1080@60: result=0` (the user32 FFI); capabilities list `Display 3 1920x1080`; rescue armed for DisplayOn (5 min); marker `on:true` |
| `POST /headless-helper/confirm` | "Confirmed. The safety net for DisplayOn is off. The session at this PC has a screen."; rescue `armed:null` |
| lease idle | 2 min 01 s after it came on: `virtual display off (no session is using it): ok=true`; device off; marker `on:false` |
| reattach | `tsdiscon 1` → session `Disc`, row `win-session` red with "Bring session back", the unlock warning and the safety note; `POST /requirements/win-session/reattach` → "Session 1 is back on the PC screen." in 2 s, session `console Active`, row green, rescue armed for Reattach |
| rescue | not confirmed: at the deadline `Rescue` ran "Safety net ran: Reattach was not confirmed in time. The session at this PC has a screen."; notice `null` (nothing was turned on, as TS) |
| startup sweep | display on, server killed by PID, restarted: 5 s later `virtual display off (left on by a previous run): ok=true`, device off |
| `POST /headless-helper/uninstall` | job `done` in 8 s: no task, no device, nothing in the driver store (`pnputil /enum-drivers`), folder gone; status `installed:false` |

Not run on the VM: a declined UAC prompt (1223) and a changed payload (10) — `ConsentPromptBehaviorAdmin=0` cannot
decline; both are covered by the fake-Windows unit tests.

## Review fix (reviewer a35c4c05 on a0e110a2)

- A helper run and a display-on ran inside the HTTP handler's future, which hyper drops when the client goes away
  mid-request (reload, closed tab, lost connection). The SYSTEM task still turned the display on, but PPM wrote no
  marker, set no idle timer and started no late watch, so the display stayed on for good and the startup sweep could
  not see it. TS keeps running the promise whatever happens to the fetch. `HelperService::run_action` and
  `VirtualDisplayLease::turn_on` now run in `tokio::spawn`; the caller only awaits the handle.
- Tests (red on a0e110a2, green after): `a_display_on_whose_request_is_dropped_mid_wait_is_still_recorded_and_turned_off`,
  `a_helper_run_whose_request_is_dropped_mid_wait_keeps_watching_for_the_answer`.
- Nit: `RealLeaseDeps` kept the abort handle of every timer that had fired; a timer now removes its own entry
  (`a_real_timer_forgets_itself_once_it_has_fired`).
- Removing the fix (both spawns and the timer cleanup) turns exactly those three red; with it, `cargo test -p ppm-server`
  at 12G: 2377 passed, 0 failed, 1 ignored, no warnings. `p10-remote-desktop` with the SDK host off and on: 89 pass each.
- VM, the Windows binary of 83813d9f run unelevated: install (8 s, no driver prompt this time); `display-on` with a
  client that gives up after 2 s: the helper answered at 2.5 s, the marker read `on: true` 4 s after the request,
  the display was set to 1920x1080@60, and the idle clock turned it off 123 s later (`DisplayOff ok=true`, marker
  `on: false`, device disabled); uninstall clean.

## Known deviations

- `RealLeaseDeps::set_mode` returns at once off Windows, where TS spends its six 500 ms tries failing. Nothing reaches
  it off Windows (display-on needs the helper, which needs win32), so nothing observable differs.
