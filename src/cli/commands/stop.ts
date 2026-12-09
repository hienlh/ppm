import { resolve } from "node:path";
import { readFileSync, writeFileSync, unlinkSync, existsSync, renameSync } from "node:fs";
import { getPpmDir, isIsolatedPpmHome } from "../../services/ppm-dir.ts";
import { reapTrackedDescendants } from "../../services/windows-process-tree.ts";
import { writeOrderedStop } from "../../services/restart-news/ordered-stop-note.ts";
import { recordRestartCaller } from "../../services/restart-news/restart-caller.ts";

const pidFile = () => resolve(getPpmDir(), "ppm.pid");
const statusFile = () => resolve(getPpmDir(), "status.json");
const cmdFile = () => resolve(getPpmDir(), ".supervisor-cmd");

/**
 * Leaves the next server start a note that this stop was ordered (`ordered-stop-note.ts`), before
 * anything is killed. On Windows `process.kill` is TerminateProcess: the supervisor's shutdown,
 * which writes the note itself on POSIX, never runs, and the server dies with it — so without this
 * the next start reads `ppm stop --kill` as a run that "did not shut down cleanly". Written into the
 * same PPM folder, keyed by the same server pid, as the supervisor's own note. Only for a server
 * still running: one already dead stopped on its own, and a note would hide that crash.
 */
function noteServerStop(serverPid: number | null | undefined, why: string): void {
  if (!serverPid) return;
  try { process.kill(serverPid, 0); } catch { return; }
  writeOrderedStop(getPpmDir(), serverPid, why);
}

function killPid(pid: number, label: string): boolean {
  try {
    process.kill(pid);
    console.log(`  Stopped ${label} (PID: ${pid})`);
    return true;
  } catch (e) {
    const err = e as NodeJS.ErrnoException;
    if (err.code !== "ESRCH") console.error(`  Failed to stop ${label}: ${err.message}`);
    return false;
  }
}

/**
 * PIDs of cloudflared processes spawned for THIS PPM_HOME: their command line
 * carries `--config <ppmDir>/cloudflared-*.yml` (and usually the binary under
 * `<ppmDir>/bin`). Anything else on the machine is not ours to kill.
 */
function findOwnCloudflaredPids(): number[] {
  if (process.platform !== "win32") return [];
  try {
    const script =
      `Get-CimInstance Win32_Process -Filter "Name='cloudflared.exe'" | ForEach-Object { "$($_.ProcessId)\`t$($_.CommandLine)" }`;
    const result = Bun.spawnSync(
      ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
      { stdout: "pipe", stderr: "ignore" },
    );
    const ppmDir = getPpmDir().replace(/\//g, "\\").toLowerCase();
    return result.stdout.toString().split("\n")
      .map((line) => line.trim().split("\t"))
      .filter((parts) => parts.length >= 2 && (parts[1] ?? "").replace(/\//g, "\\").toLowerCase().includes(ppmDir))
      .map((parts) => parseInt(parts[0]!, 10))
      .filter((pid) => !isNaN(pid));
  } catch {
    return [];
  }
}

function findPidsByName(name: string): number[] {
  try {
    if (process.platform === "win32") {
      // Windows: use wmic to find processes
      const result = Bun.spawnSync(
        ["wmic", "process", "where", `CommandLine like '%${name}%'`, "get", "ProcessId", "/format:csv"],
        { stdout: "pipe", stderr: "ignore" },
      );
      const output = result.stdout.toString().trim();
      if (!output) return [];
      return output.split("\n").slice(1)
        .map((line) => parseInt(line.trim().split(",").pop() ?? "", 10))
        .filter((pid) => !isNaN(pid) && pid !== process.pid);
    }
    // macOS/Linux: use pgrep
    const result = Bun.spawnSync(["pgrep", "-fl", name], { stdout: "pipe", stderr: "ignore" });
    const output = result.stdout.toString().trim();
    if (!output) return [];
    return output.split("\n")
      .map((line) => parseInt(line.trim(), 10))
      .filter((pid) => !isNaN(pid) && pid !== process.pid);
  } catch { return []; }
}

function killAllByName(name: string): number {
  // Matches by command line across the whole machine, so it would take down the
  // user's real tunnel from an isolated test run.
  if (isIsolatedPpmHome()) return 0;
  const pids = findPidsByName(name);
  let killed = 0;
  for (const pid of pids) {
    if (killPid(pid, name)) killed++;
  }
  return killed;
}

/** `requestedBy`: a `ppm restart` that stops first has already recorded who ran it. */
export async function stopServer(options?: { all?: boolean; kill?: boolean; requestedBy?: string }) {
  const requestedBy = options?.requestedBy
    ?? await recordRestartCaller(getPpmDir(), "stop", options?.all ? "--all" : options?.kill ? "--kill" : undefined);
  if (options?.all) {
    console.log("  Stopping all PPM and cloudflared processes...\n");
    // Stop via system service manager first (prevents Restart=always from restarting)
    try {
      const { getAutoStartStatus } = await import("../../services/autostart-register.ts");
      const autoStatus = getAutoStartStatus();
      if (autoStatus.enabled && autoStatus.running && !isIsolatedPpmHome()) {
        if (process.platform === "linux") {
          Bun.spawnSync({ cmd: ["systemctl", "--user", "stop", "ppm.service"], stdout: "ignore", stderr: "ignore" });
        } else if (process.platform === "darwin") {
          const { getPlistPath } = await import("../../services/autostart-generator.ts");
          Bun.spawnSync({ cmd: ["launchctl", "bootout", `gui/${process.getuid!()}`, getPlistPath()], stdout: "ignore", stderr: "ignore" });
        }
        await Bun.sleep(2000);
      }
    } catch {}
    const cfKilled = killAllByName("cloudflared");
    let killed = 0;
    if (existsSync(statusFile())) {
      try {
        const data = JSON.parse(readFileSync(statusFile(), "utf-8"));
        noteServerStop(data.pid, "ppm stop --all");
        // Kill supervisor first (cascades to server + tunnel children)
        if (data.supervisorPid) { killPid(data.supervisorPid, "supervisor"); killed++; }
        if (data.pid) { killPid(data.pid, "server"); killed++; }
        if (data.tunnelPid) { killPid(data.tunnelPid, "tunnel"); killed++; }
        // The edge forwarder is spawned detached so it survives an upgrade's
        // self-replace — which means killing the supervisor does NOT take it
        // down. Left running it keeps holding the public port and the next
        // `ppm start` collides with it.
        if (data.edgePid) { killPid(data.edgePid, "edge"); killed++; }
      } catch {}
    }
    if (existsSync(pidFile())) {
      try {
        const pid = parseInt(readFileSync(pidFile(), "utf-8").trim(), 10);
        if (!isNaN(pid)) { killPid(pid, "supervisor/server (pidfile)"); killed++; }
      } catch {}
    }
    // Windows: server grandchildren (Claude SDK subprocesses) survive the
    // PID kills above and keep the inherited listening-socket handle open
    // (zombie port). Reap them from the supervisor's descendant snapshot.
    await reapTrackedDescendants((m) => console.log(`  ${m}`));
    cleanup();
    console.log(`\n  Done. Killed ${cfKilled} cloudflared + ${killed} PPM process(es).`);
    return;
  }

  // Full shutdown: --kill flag or `ppm down`
  if (options?.kill) {
    return hardStop();
  }

  // Default: soft stop — kill server only, supervisor stays alive
  return softStopCmd(requestedBy);
}

/** Soft stop: write command file + signal supervisor → kills server only */
async function softStopCmd(requestedBy: string) {
  let status: Record<string, unknown> | null = null;
  if (existsSync(statusFile())) {
    try { status = JSON.parse(readFileSync(statusFile(), "utf-8")); } catch {}
  }

  const supervisorPid = (status?.supervisorPid as number) ?? null;

  if (!supervisorPid) {
    // No supervisor — fall back to hard stop (legacy)
    return hardStop();
  }

  // Check if supervisor is alive
  try { process.kill(supervisorPid, 0); } catch {
    console.log("Supervisor not running. Cleaning up.");
    cleanup();
    return;
  }

  // Already stopped?
  if ((status?.state as string) === "stopped") {
    console.log("PPM server is already stopped. Supervisor still alive.");
    console.log("Use 'ppm stop --kill' or 'ppm down' to fully shut down.");
    return;
  }

  // Write soft stop command file + signal supervisor (Windows: polling picks it up)
  writeFileSync(cmdFile(), JSON.stringify({ action: "soft_stop", requestedBy }));
  if (process.platform !== "win32") {
    try { process.kill(supervisorPid, "SIGUSR2"); } catch (e) {
      console.error(`  Failed to signal supervisor: ${e}`);
      return;
    }
  }

  // Wait for state to change to "stopped" in status.json
  const start = Date.now();
  while (Date.now() - start < 5000) {
    await Bun.sleep(500);
    try {
      const data = JSON.parse(readFileSync(statusFile(), "utf-8"));
      if (data.state === "stopped") {
        console.log("PPM server stopped. Supervisor still alive (Cloud WS + tunnel).");
        console.log("Use 'ppm start' to restart or 'ppm stop --kill' to fully shut down.");
        return;
      }
    } catch {}
  }
  console.log("PPM server stop requested.");
}

/** Hard stop: SIGTERM supervisor → everything dies (current behavior) */
async function hardStop() {
  // Stop via system service manager first (prevents Restart=always from restarting)
  try {
    const { getAutoStartStatus } = await import("../../services/autostart-register.ts");
    const autoStatus = getAutoStartStatus();
    if (autoStatus.enabled && autoStatus.running && !isIsolatedPpmHome()) {
      if (process.platform === "linux") {
        Bun.spawnSync({ cmd: ["systemctl", "--user", "stop", "ppm.service"], stdout: "ignore", stderr: "ignore" });
        await Bun.sleep(2000);
      } else if (process.platform === "darwin") {
        const { getPlistPath } = await import("../../services/autostart-generator.ts");
        // bootout stops the service; plist stays in LaunchAgents for next login auto-load
        Bun.spawnSync({ cmd: ["launchctl", "bootout", `gui/${process.getuid!()}`, getPlistPath()], stdout: "ignore", stderr: "ignore" });
        await Bun.sleep(2000);
      }
    }
  } catch {}

  let status: { pid?: number; tunnelPid?: number; supervisorPid?: number; edgePid?: number; profile?: string } | null = null;

  if (existsSync(statusFile())) {
    try { status = JSON.parse(readFileSync(statusFile(), "utf-8")); } catch {}
  }

  const pidFromFile = existsSync(pidFile())
    ? parseInt(readFileSync(pidFile(), "utf-8").trim(), 10)
    : NaN;

  const supervisorPid = status?.supervisorPid ?? null;
  const serverPid = status?.pid ?? null;
  const tunnelPid = status?.tunnelPid ?? null;
  const edgePid = status?.edgePid ?? null;
  const fallbackPid = isNaN(pidFromFile) ? null : pidFromFile;
  // A supervisor holding this database that status.json does not name (two started side by side
  // before the one-supervisor lock, or one whose status was overwritten): nothing else stops it.
  const { dbFileForProfile, supervisorLockHolder } = await import("../../services/ppm-instance-locks.ts");
  const dbFile = dbFileForProfile(status?.profile);
  const unnamedHolder = await supervisorLockHolder(dbFile);
  const straySupervisor = unnamedHolder !== null && unnamedHolder !== supervisorPid ? unnamedHolder : null;

  if (!supervisorPid && !serverPid && !tunnelPid && !edgePid && !fallbackPid && !straySupervisor) {
    console.log("No PPM daemon running.");
    cleanup();
    return;
  }

  noteServerStop(serverPid, "ppm stop --kill or ppm down");
  // Before anything dies: PPM's watchdog task restarts a run whose status says it is live and whose
  // supervisor is gone, and between the kill below and the file's removal at the end that is
  // exactly what this looks like. "stopping" is not a live state.
  markStopping();

  // Kill supervisor first — its SIGTERM handler kills server + tunnel children
  if (supervisorPid) {
    killPid(supervisorPid, "supervisor");
    await Bun.sleep(2000);
  } else if (fallbackPid) {
    killPid(fallbackPid, "supervisor/server (pidfile)");
    await Bun.sleep(1000);
  }

  if (straySupervisor) {
    killPid(straySupervisor, `supervisor status.json does not name, holding ${dbFile}`);
    await Bun.sleep(1000);
  }

  // Kill remaining children if supervisor didn't clean them up
  if (serverPid) {
    try { process.kill(serverPid, 0); killPid(serverPid, "server"); } catch {}
  }
  if (tunnelPid) {
    try { process.kill(tunnelPid, 0); killPid(tunnelPid, "tunnel"); } catch {}
  }
  // The edge forwarder is spawned detached so it survives an upgrade's self-replace, so the
  // supervisor's death never takes it down. Left running it holds the public port, and the next
  // `ppm start` waited four retries before reclaiming it as a stale PPM process.
  if (edgePid) {
    try { process.kill(edgePid, 0); killPid(edgePid, "edge"); } catch {}
  }

  // Windows fallback: kill orphan cloudflared processes — but only OURS.
  // `taskkill /IM cloudflared.exe` would also take down every other
  // cloudflared on the box: a second PPM_HOME instance, the user's own named
  // tunnels, or another PPM's production tunnel (which then rotates its URL).
  // Our processes are recognisable by the config/binary path under this
  // PPM_HOME, so match on that and kill by exact PID.
  if (process.platform === "win32") {
    for (const pid of findOwnCloudflaredPids()) killPid(pid, "orphan tunnel");
    // process.kill on Windows is TerminateProcess — the supervisor's shutdown
    // handler never runs, so its server grandchildren survive and keep the
    // inherited listening-socket handle open (zombie port). Reap them here.
    await reapTrackedDescendants((m) => console.log(`  ${m}`));
  }

  cleanup();
  console.log("PPM stopped.");
}

function markStopping(): void {
  try {
    const data = JSON.parse(readFileSync(statusFile(), "utf-8"));
    const tmp = `${statusFile()}.${process.pid}.tmp`;
    writeFileSync(tmp, JSON.stringify({ ...data, state: "stopping" }));
    renameSync(tmp, statusFile());
  } catch { /* no status: nothing for the watchdog to misread */ }
}

function cleanup() {
  if (existsSync(statusFile())) unlinkSync(statusFile());
  if (existsSync(pidFile())) unlinkSync(pidFile());
}
