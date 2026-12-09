import { existsSync, mkdirSync, writeFileSync, unlinkSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { homedir } from "node:os";
import {
  type AutoStartConfig,
  PLIST_LABEL,
  TASK_NAME,
  generatePlist,
  getPlistPath,
  generateSystemdService,
  getServicePath,
  generateVbsWrapper,
  encodeVbsFile,
  WINDOWS_TASK_VERSION,
  getVbsPath,
  generateTaskXml,
  getTaskXmlPath,
  buildRegDeleteCommand,
  buildSchtasksCreateCommand,
  buildSchtasksDeleteCommand,
  buildSchtasksQueryCommand,
  getCurrentWindowsUserId,
} from "./autostart-generator.ts";
import { readWindowsAccountName } from "./windows-account-name.ts";
import { isIsolatedPpmHome } from "./ppm-dir.ts";
import { createLogger } from "./logger.ts";

const log = createLogger("autostart");

export interface AutoStartStatus {
  enabled: boolean;
  running: boolean;
  platform: string;
  servicePath: string | null;
  details: string;
}

const METADATA_FILE = resolve(homedir(), ".ppm", "autostart.json");

/**
 * The launchd plist / systemd unit live under the real `$HOME` and are
 * machine-global, so PPM_HOME does not isolate them. Registering or removing
 * one from an isolated run would hijack the user's live service.
 */
/**
 * Run a read-only status probe, treating a missing executable as "not registered".
 *
 * `Bun.spawnSync` *throws* when the binary is not on PATH — it does not return exit 127 —
 * and `getAutoStartStatus()` sits on the `ppm start` (`server/index.ts`) and `ppm stop`
 * paths. So a Linux box without systemd, or any container that has no `systemctl`, died
 * there instead of falling back to spawning the supervisor directly.
 */
function probe(cmd: string[]): { stdout: string; exitCode: number } | null {
  try {
    const r = Bun.spawnSync({ cmd, stdout: "pipe", stderr: "ignore" });
    return { stdout: r.stdout.toString(), exitCode: r.exitCode };
  } catch {
    return null;
  }
}

function skipIsolated(action: "enable" | "disable"): string {
  const msg = `Auto-start ${action} skipped: PPM_HOME is isolated (${process.env.PPM_HOME}) — refusing to modify the real service manager`;
  console.warn(`  ${msg}`);
  return msg;
}

interface AutoStartMetadata {
  enabled: boolean;
  platform: string;
  servicePath: string;
  createdAt: string;
  config: AutoStartConfig;
  /** Windows: the task definition's version (`WINDOWS_TASK_VERSION`); absent = registered before versions. */
  taskVersion?: number;
}

/** Save autostart metadata to ~/.ppm/autostart.json */
function saveMetadata(meta: AutoStartMetadata): void {
  const dir = dirname(METADATA_FILE);
  if (!existsSync(dir)) mkdirSync(dir, { recursive: true });
  writeFileSync(METADATA_FILE, JSON.stringify(meta, null, 2));
}

/** Load autostart metadata */
function loadMetadata(): AutoStartMetadata | null {
  try {
    if (!existsSync(METADATA_FILE)) return null;
    return JSON.parse(readFileSync(METADATA_FILE, "utf-8"));
  } catch {
    return null;
  }
}

/** Remove autostart metadata file */
function removeMetadata(): void {
  try {
    if (existsSync(METADATA_FILE)) unlinkSync(METADATA_FILE);
  } catch {}
}

// ─── macOS ──────────────────────────────────────────────────────────────

async function enableMacOS(config: AutoStartConfig, opts?: { skipStart?: boolean }): Promise<string> {
  const plistPath = getPlistPath();
  const plistDir = dirname(plistPath);

  if (!existsSync(plistDir)) mkdirSync(plistDir, { recursive: true });
  writeFileSync(plistPath, generatePlist(config));

  // Skip loading if supervisor is already running from direct spawn
  if (!opts?.skipStart) {
    // Unload first if already loaded (ignore errors)
    Bun.spawnSync({
      cmd: ["launchctl", "bootout", `gui/${process.getuid!()}`, plistPath],
      stdout: "ignore", stderr: "ignore",
    });

    // Load the agent
    const result = Bun.spawnSync({
      cmd: ["launchctl", "bootstrap", `gui/${process.getuid!()}`, plistPath],
      stdout: "pipe", stderr: "pipe",
    });

    if (result.exitCode !== 0) {
      // Fallback to legacy syntax
      const legacy = Bun.spawnSync({
        cmd: ["launchctl", "load", plistPath],
        stdout: "pipe", stderr: "pipe",
      });
      if (legacy.exitCode !== 0) {
        // Leave nothing registered: a plist that never loaded would still fire
        // RunAtLoad at next login, on top of whatever the caller fell back to.
        try { unlinkSync(plistPath); } catch {}
        const err = legacy.stderr.toString().trim() || result.stderr.toString().trim();
        throw new Error(`launchctl bootstrap failed: ${err}`);
      }
    }
  }

  saveMetadata({
    enabled: true,
    platform: "darwin",
    servicePath: plistPath,
    createdAt: new Date().toISOString(),
    config,
  });

  return plistPath;
}

async function disableMacOS(): Promise<void> {
  const plistPath = getPlistPath();

  // Unload
  Bun.spawnSync({
    cmd: ["launchctl", "bootout", `gui/${process.getuid!()}`, plistPath],
    stdout: "ignore", stderr: "ignore",
  });
  // Legacy fallback
  Bun.spawnSync({
    cmd: ["launchctl", "unload", plistPath],
    stdout: "ignore", stderr: "ignore",
  });

  // Remove plist file
  try { if (existsSync(plistPath)) unlinkSync(plistPath); } catch {}
  removeMetadata();
}

function statusMacOS(): AutoStartStatus {
  const plistPath = getPlistPath();
  const fileExists = existsSync(plistPath);

  // Check if loaded
  const isLoaded = probe(["launchctl", "list"])?.stdout.includes(PLIST_LABEL) ?? false;
  return mapMacStatus(fileExists, isLoaded, plistPath);
}

/**
 * The enabled/running split for launchd, kept pure so it can be tested anywhere.
 *
 * Mirrors systemd's is-enabled / is-active split: the plist on disk is the registration,
 * the loaded job is the running state. Tying `enabled` to `isLoaded` made
 * "enabled && !running" unsatisfiable, so `ppm start` could never take the launchd path
 * and always spawned the supervisor directly — the regression this guards.
 */
export function mapMacStatus(fileExists: boolean, isLoaded: boolean, plistPath: string): AutoStartStatus {
  return {
    enabled: fileExists,
    running: isLoaded,
    platform: "darwin (launchd)",
    servicePath: fileExists ? plistPath : null,
    details: fileExists
      ? isLoaded ? "Loaded and running" : "Plist exists but not loaded"
      : "Not configured",
  };
}

/**
 * Decide whether `ppm start` should hand the supervisor to the OS service
 * manager instead of spawning it directly from the CLI.
 *
 * Linux: only when the unit is registered but inactive (crash recovery).
 * macOS: always. Terminal.app SIGTERMs every process that originated from a
 * window when that window closes — setsid/detached does not escape it (verified
 * 2026-09-02) — so a directly spawned supervisor dies with the shell that ran
 * `ppm start`. launchd is the only parent Terminal cannot reach.
 * Isolated PPM_HOME never touches the real service manager.
 */
export function shouldStartViaService(
  platform: NodeJS.Platform,
  status: Pick<AutoStartStatus, "enabled" | "running">,
  isolated: boolean,
): boolean {
  if (isolated) return false;
  if (platform === "darwin") return true;
  if (platform === "linux") return status.enabled && !status.running;
  return false;
}

// ─── Linux ──────────────────────────────────────────────────────────────

async function enableLinux(config: AutoStartConfig, opts?: { skipStart?: boolean }): Promise<string> {
  const servicePath = getServicePath();
  const serviceDir = dirname(servicePath);

  if (!existsSync(serviceDir)) mkdirSync(serviceDir, { recursive: true });
  writeFileSync(servicePath, generateSystemdService(config));

  // Reload daemon
  const reload = Bun.spawnSync({
    cmd: ["systemctl", "--user", "daemon-reload"],
    stdout: "ignore", stderr: "pipe",
  });
  if (reload.exitCode !== 0) {
    throw new Error(`systemctl daemon-reload failed: ${reload.stderr.toString().trim()}`);
  }

  // Enable
  const enable = Bun.spawnSync({
    cmd: ["systemctl", "--user", "enable", "ppm.service"],
    stdout: "pipe", stderr: "pipe",
  });
  if (enable.exitCode !== 0) {
    throw new Error(`systemctl enable failed: ${enable.stderr.toString().trim()}`);
  }

  // Start (skip if supervisor is already running from direct spawn)
  if (!opts?.skipStart) {
    const start = Bun.spawnSync({
      cmd: ["systemctl", "--user", "start", "ppm.service"],
      stdout: "ignore", stderr: "pipe",
    });
    // Without this the only symptom is `ppm start` saying the server did not come up.
    if (start.exitCode !== 0) {
      log.error(`systemctl --user start ppm.service failed (exit ${start.exitCode}): ${start.stderr.toString().trim().slice(0, 300)}`);
    }
  }

  // Enable lingering so service runs at boot without login
  const linger = Bun.spawnSync({
    cmd: ["loginctl", "enable-linger", process.env.USER || ""],
    stdout: "ignore", stderr: "pipe",
  });
  if (linger.exitCode !== 0) {
    const reason = linger.stderr.toString().trim().slice(0, 200);
    log.warn(`loginctl enable-linger failed (exit ${linger.exitCode}) — PPM will not start until ${process.env.USER || "this user"} logs in${reason ? `: ${reason}` : ""}`);
  }

  saveMetadata({
    enabled: true,
    platform: "linux",
    servicePath,
    createdAt: new Date().toISOString(),
    config,
  });

  return servicePath;
}

async function disableLinux(): Promise<void> {
  // Stop + disable
  Bun.spawnSync({
    cmd: ["systemctl", "--user", "stop", "ppm.service"],
    stdout: "ignore", stderr: "ignore",
  });
  Bun.spawnSync({
    cmd: ["systemctl", "--user", "disable", "ppm.service"],
    stdout: "ignore", stderr: "ignore",
  });

  // Remove service file
  const servicePath = getServicePath();
  try { if (existsSync(servicePath)) unlinkSync(servicePath); } catch {}

  // Reload
  Bun.spawnSync({
    cmd: ["systemctl", "--user", "daemon-reload"],
    stdout: "ignore", stderr: "ignore",
  });

  removeMetadata();
}

function statusLinux(): AutoStartStatus {
  const servicePath = getServicePath();
  const fileExists = existsSync(servicePath);

  // Check enabled
  const enabled = probe(["systemctl", "--user", "is-enabled", "ppm.service"]);
  const isEnabled = enabled?.stdout.trim() === "enabled";

  // Check active
  const active = probe(["systemctl", "--user", "is-active", "ppm.service"]);
  const isActive = active?.stdout.trim() === "active";

  return {
    enabled: isEnabled,
    running: isActive,
    platform: "linux (systemd)",
    servicePath: fileExists ? servicePath : null,
    details: !fileExists
      ? "Not configured"
      : isEnabled && isActive ? "Enabled and running"
      : isEnabled ? "Enabled but not running"
      : "Service file exists but not enabled",
  };
}

// ─── Windows ────────────────────────────────────────────────────────────

async function enableWindows(config: AutoStartConfig): Promise<string> {
  const vbsPath = getVbsPath();
  const xmlPath = getTaskXmlPath();
  const vbsDir = dirname(vbsPath);

  if (!existsSync(vbsDir)) mkdirSync(vbsDir, { recursive: true });
  writeFileSync(vbsPath, encodeVbsFile(generateVbsWrapper()));

  // Task Scheduler only accepts a definition file encoded as UTF-16 and reads
  // the BOM to detect it; a UTF-8 file is rejected as malformed XML.
  // The principal is the account Windows reports for this process, not `USERDOMAIN`, which over
  // SSH on a workgroup machine names the workgroup and makes schtasks refuse the task.
  const userId = getCurrentWindowsUserId(await readWindowsAccountName());
  writeFileSync(xmlPath, `\ufeff${generateTaskXml(vbsPath, userId)}`, "utf16le");

  // Register an At-logon scheduled task (no admin). More reliable than the
  // HKCU Run key, which startup-cleaner utilities sweep and which can silently
  // fail to fire at logon.
  const cmd = buildSchtasksCreateCommand(xmlPath);
  const result = Bun.spawnSync({ cmd, stdout: "pipe", stderr: "pipe" });

  if (result.exitCode !== 0) {
    // Leave nothing half-registered: a stale wrapper and definition on disk
    // make the next `ppm autostart status` look configured when no task exists.
    try { unlinkSync(vbsPath); } catch {}
    try { unlinkSync(xmlPath); } catch {}
    const err = result.stderr.toString().trim() || result.stdout.toString().trim();
    throw new Error(`schtasks create failed: ${err}`);
  }

  // Remove the legacy Run key entry so PPM isn't launched twice on machines
  // that were registered by an older version.
  Bun.spawnSync({ cmd: buildRegDeleteCommand(), stdout: "ignore", stderr: "ignore" });

  saveMetadata({
    enabled: true,
    platform: "win32",
    servicePath: vbsPath,
    createdAt: new Date().toISOString(),
    config,
    taskVersion: WINDOWS_TASK_VERSION,
  });

  return vbsPath;
}

/**
 * The config of a Windows task registered by an older definition (before the watchdog trigger),
 * or null when there is none or it is current. The supervisor re-registers such a task at start,
 * so upgrading PPM is all it takes to get the watchdog.
 */
export function staleWindowsTaskConfig(): AutoStartConfig | null {
  const meta = loadMetadata();
  if (!meta?.enabled || meta.platform !== "win32") return null;
  return (meta.taskVersion ?? 1) < WINDOWS_TASK_VERSION ? meta.config : null;
}

async function disableWindows(): Promise<void> {
  // Remove the scheduled task and any legacy Run key entry
  Bun.spawnSync({ cmd: buildSchtasksDeleteCommand(), stdout: "ignore", stderr: "ignore" });
  Bun.spawnSync({ cmd: buildRegDeleteCommand(), stdout: "ignore", stderr: "ignore" });

  // Remove VBS wrapper and task definition
  const vbsPath = getVbsPath();
  try { if (existsSync(vbsPath)) unlinkSync(vbsPath); } catch {}
  const xmlPath = getTaskXmlPath();
  try { if (existsSync(xmlPath)) unlinkSync(xmlPath); } catch {}

  removeMetadata();
}

function statusWindows(): AutoStartStatus {
  const vbsPath = getVbsPath();
  const fileExists = existsSync(vbsPath);

  // Check if the scheduled task exists
  const result = probe(buildSchtasksQueryCommand());
  const taskExists = result?.exitCode === 0 && result.stdout.includes(TASK_NAME);

  return {
    enabled: taskExists,
    running: false, // Can't detect running state from the task registration
    platform: "windows (Task Scheduler)",
    servicePath: fileExists ? vbsPath : null,
    details: taskExists
      ? "Registered (will run at next logon)"
      : "Not configured",
  };
}

// ─── Public API ─────────────────────────────────────────────────────────

/** Enable auto-start for the current platform. skipStart=true registers without starting (when supervisor is already running). */
export async function enableAutoStart(config: AutoStartConfig, opts?: { skipStart?: boolean }): Promise<string> {
  if (isIsolatedPpmHome()) return skipIsolated("enable");
  const platform = process.platform;
  let servicePath: string;
  if (platform === "darwin") servicePath = await enableMacOS(config, opts);
  else if (platform === "linux") servicePath = await enableLinux(config, opts);
  else if (platform === "win32") servicePath = await enableWindows(config);
  else throw new Error(`Auto-start not supported on ${platform}`);
  // Also reached from `ppm start` and the supervisor's stale-unit self-heal, not only the CLI.
  log.info(`Autostart registered: ${platform} ${servicePath} (skipStart=${!!opts?.skipStart})`);
  return servicePath;
}

/**
 * Disable auto-start for the current platform. Returns what happened, so a refusal is
 * not reported as a success — `ppm autostart disable` printed "Auto-start disabled"
 * even when the isolation guard had made it do nothing.
 */
export async function disableAutoStart(): Promise<string> {
  if (isIsolatedPpmHome()) return skipIsolated("disable");
  const platform = process.platform;
  if (platform === "darwin") await disableMacOS();
  else if (platform === "linux") await disableLinux();
  else if (platform === "win32") await disableWindows();
  else throw new Error(`Auto-start not supported on ${platform}`);
  log.info(`Autostart removed: ${platform}`);
  return "Auto-start disabled. PPM will no longer start on boot.";
}

/** Get auto-start status for the current platform */
export function getAutoStartStatus(): AutoStartStatus {
  const platform = process.platform;
  if (platform === "darwin") return statusMacOS();
  if (platform === "linux") return statusLinux();
  if (platform === "win32") return statusWindows();
  return {
    enabled: false,
    running: false,
    platform: `${platform} (unsupported)`,
    servicePath: null,
    details: `Auto-start not supported on ${platform}`,
  };
}

/**
 * Detect whether an existing systemd unit file is outdated and needs
 * regeneration. Flags units missing Type=notify or still using Restart=on-failure
 * (should be Restart=always to survive upgrade-induced systemd restarts).
 * Linux-only; returns false elsewhere.
 */
export function isAutoStartUnitStale(): boolean {
  if (process.platform !== "linux") return false;
  try {
    const path = getServicePath();
    if (!existsSync(path)) return false;
    const content = readFileSync(path, "utf-8");
    if (!content.includes("Type=notify")) return true;
    if (content.includes("Restart=on-failure")) return true;
    return false;
  } catch {
    return false;
  }
}

export { loadMetadata, METADATA_FILE };
