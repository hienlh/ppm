import { homedir } from "node:os";
import { resolve } from "node:path";
import { windowsCommandLine } from "./windows-command-line-quote.ts";

export interface AutoStartConfig {
  port: number;
  host: string;
  share: boolean;
  profile?: string;
  minimal?: boolean;
}

/** Detect whether running from compiled binary or bun runtime */
export function isCompiledBinary(): boolean {
  // Compiled Bun binaries don't have "bun" in execPath
  return !process.execPath.includes("bun");
}

/** Resolve the absolute path to the bun binary */
export function resolveBunPath(): string {
  // 1. Current process is bun itself
  if (process.execPath.includes("bun")) return process.execPath;

  // 2. Check ~/.bun/bin/bun
  const home = homedir();
  const bunHome = resolve(home, ".bun", "bin", "bun");
  try {
    const { existsSync } = require("node:fs") as typeof import("node:fs");
    if (existsSync(bunHome)) return bunHome;
  } catch {}

  // 3. Check PATH via which/where
  try {
    const cmd = process.platform === "win32" ? ["where", "bun"] : ["which", "bun"];
    const result = Bun.spawnSync({ cmd, stdout: "pipe", stderr: "ignore" });
    const path = result.stdout.toString().trim().split("\n")[0];
    if (path) return path;
  } catch {}

  throw new Error("Could not resolve bun binary. Install Bun or add it to PATH.");
}

/** Build the command array for the PPM supervisor process */
export function buildExecCommand(config: AutoStartConfig): string[] {
  if (isCompiledBinary()) {
    // Compiled binary: just run self with __supervise__ args
    const args = [process.execPath, "__supervise__", String(config.port), config.host];
    if (config.profile) args.push(config.profile);
    if (config.share) args.push("--share");
    if (config.minimal) args.push("--minimal");
    return args;
  }

  // Bun runtime: bun run <script> __supervise__ <port> <host> [profile]
  const bunPath = resolveBunPath();
  const scriptPath = resolve(import.meta.dir, "supervisor.ts");
  const args = [bunPath, "run", scriptPath, "__supervise__", String(config.port), config.host];
  if (config.profile) args.push(config.profile);
  if (config.share) args.push("--share");
  if (config.minimal) args.push("--minimal");
  return args;
}

// ─── macOS launchd plist ────────────────────────────────────────────────

const PLIST_LABEL = "com.hienlh.ppm";

export function getPlistPath(): string {
  return resolve(homedir(), "Library", "LaunchAgents", `${PLIST_LABEL}.plist`);
}

/**
 * PATH for the launchd job: bun's directory first, then whatever the shell
 * running `ppm start` / `ppm autostart enable` had, then the standard dirs.
 * Deduplicated, order preserved. Exported for tests.
 */
export function buildLaunchdPath(shellPath: string | undefined = process.env.PATH): string {
  const bunDir = isCompiledBinary() ? "" : resolve(resolveBunPath(), "..");
  const candidates = [
    bunDir,
    ...(shellPath ?? "").split(":"),
    "/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin",
  ];
  return [...new Set(candidates.filter(Boolean))].join(":");
}

/** Generate macOS launchd plist XML content */
export function generatePlist(config: AutoStartConfig): string {
  const cmd = buildExecCommand(config);
  const logPath = resolve(homedir(), ".ppm", "ppm-launchd.log");

  const programArgs = cmd
    .map((arg) => `        <string>${escapeXml(arg)}</string>`)
    .join("\n");

  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>${PLIST_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
${programArgs}
    </array>
    <!-- launchd's GUI domain PATH is /usr/bin:/bin:/usr/sbin:/sbin. Every
         \`ppm start\` on macOS now runs here, so carry the invoking shell's PATH
         (bun, homebrew, node) or chat Bash tools and the tunnel binary lookup
         lose what the user has in their terminal. -->
    <key>EnvironmentVariables</key>
    <dict>
        <key>PATH</key>
        <string>${escapeXml(buildLaunchdPath())}</string>
    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <!-- No AbandonProcessGroup: upgrades exit and let KeepAlive restart us, so
         there is no replacement to protect. Letting launchd tear down the
         process group is what reaps the server and its Claude SDK children —
         abandoning it orphaned them holding the listening socket, which forced
         the next supervisor onto a fallback port and left a duplicate behind. -->
    <key>StandardOutPath</key>
    <string>${escapeXml(logPath)}</string>
    <key>StandardErrorPath</key>
    <string>${escapeXml(logPath)}</string>
    <key>WorkingDirectory</key>
    <string>${escapeXml(resolve(homedir(), ".ppm"))}</string>
    <key>ThrottleInterval</key>
    <integer>10</integer>
</dict>
</plist>
`;
}

// ─── Linux systemd service ──────────────────────────────────────────────

export function getServicePath(): string {
  return resolve(homedir(), ".config", "systemd", "user", "ppm.service");
}

/** Generate Linux systemd user service file content */
export function generateSystemdService(config: AutoStartConfig): string {
  const cmd = buildExecCommand(config);
  const execStart = cmd.map(shellEscape).join(" ");
  // Bun is a runtime dependency even when PPM itself is a compiled binary: the extension
  // installer spawns bare `bun add` / `bun remove` (extension-installer.ts), and a systemd
  // user unit inherits a PATH that does not include ~/.bun/bin. Skipping this line whenever
  // PPM was not started *by* bun left extension install/search failing with
  // `Executable not found in $PATH: "bun"`. The launchd plist already carries a PATH through
  // for the same reason.
  let bunDir = "";
  try {
    bunDir = resolve(resolveBunPath(), "..");
  } catch {
    // No bun installed — there is no directory to add, and the feature that needs it says so.
  }

  // Build PATH with bun directory prepended
  const envPath = bunDir
    ? `Environment="PATH=${bunDir}:/usr/local/bin:/usr/bin:/bin"`
    : "";

  return `[Unit]
Description=PPM - Personal Project Manager
Documentation=https://github.com/hienlh/ppm
After=network-online.target
Wants=network-online.target

[Service]
Type=notify
NotifyAccess=all
ExecStart=${execStart}
Restart=always
RestartSec=3
TimeoutStartSec=60
TimeoutStopSec=10
KillMode=mixed
${envPath}
WorkingDirectory=${homedir()}/.ppm

[Install]
WantedBy=default.target
`;
}

// ─── Windows Registry Run key ───────────────────────────────────────────
// Uses HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Run — no admin needed

const TASK_NAME = "PPM";
const WIN_REG_KEY = "HKCU\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run";

/**
 * The command PPM's Windows task runs: one watchdog check (`__ensure_supervisor__`), which starts
 * the supervisor when it is not running and PPM is wanted, and otherwise exits at once.
 */
export function buildWatchdogCommand(): string[] {
  if (isCompiledBinary()) return [process.execPath, "__ensure_supervisor__"];
  return [resolveBunPath(), "run", resolve(import.meta.dir, "..", "index.ts"), "__ensure_supervisor__"];
}

/** Bumped whenever the task's definition changes; a task registered by an older one is re-registered. */
export const WINDOWS_TASK_VERSION = 2;

/**
 * Windows VBScript wrapper: runs the watchdog check hidden (no console window flashes every 2 minutes).
 * Each argument is quoted for the child: an npm install under a user name with a space puts
 * `index.ts` at `C:\Users\Games Room\…`, which unquoted reached bun as `C:\Users\Games`.
 */
export function generateVbsWrapper(cmd: string[] = buildWatchdogCommand()): string {
  const exe = cmd[0]!;
  const args = windowsCommandLine(cmd.slice(1));
  return `Set objShell = CreateObject("WScript.Shell")
objShell.Run """${exe.replace(/\\/g, "\\\\")}""` +
    ` ${args.replace(/"/g, '""')}", 0, False
`;
}

/**
 * The wrapper's bytes as Windows Script Host reads them: UTF-16LE with a BOM. A file without a
 * BOM is read in the ANSI code page, so a path with a character outside it (`C:\Users\Hiền`,
 * `O’Brien`, an emoji) reached wscript mangled, and the task never started PPM, silently.
 */
export function encodeVbsFile(text: string): Buffer {
  return Buffer.from(`\ufeff${text}`, "utf16le");
}

export function getVbsPath(): string {
  return resolve(homedir(), ".ppm", "run-ppm.vbs");
}

/** Build reg command to remove the legacy PPM Run-key entry (migration cleanup) */
export function buildRegDeleteCommand(): string[] {
  return [
    "reg", "delete", WIN_REG_KEY,
    "/v", TASK_NAME,
    "/f",
  ];
}

// ─── Windows Task Scheduler (At-logon) ──────────────────────────────────
// Preferred over the HKCU Run key: fires reliably at logon and is not swept
// by third-party "startup cleaner" utilities that only target Run keys and
// the Startup folder. No admin required for a current-user logon task.

/**
 * The account the task runs as, and whose logon fires it — `DOMAIN\user`, or
 * bare user name when the machine reports no domain.
 *
 * `accountName` is the name Windows itself gives the signed-in account
 * (`readWindowsAccountName`), and wins whenever it is known. The environment is
 * only the fallback, because it can name a domain the account is not in: over
 * SSH on a machine in a workgroup, `USERDOMAIN` is the workgroup ("WORKGROUP"),
 * and schtasks refuses `WORKGROUP\user` with "No mapping between account names
 * and security IDs" — the account is `<COMPUTERNAME>\user`.
 */
export function getCurrentWindowsUserId(accountName?: string): string {
  if (accountName?.includes("\\")) return accountName;
  const user = process.env.USERNAME ?? "";
  const domain = process.env.USERDOMAIN ?? process.env.COMPUTERNAME ?? "";
  return domain ? `${domain}\\${user}` : user;
}

export function getTaskXmlPath(): string {
  return resolve(homedir(), ".ppm", "ppm-task.xml");
}

/**
 * Task Scheduler XML for the At-logon task.
 *
 * `schtasks /SC ONLOGON` cannot express *which* user's logon fires the task:
 * it always emits a LogonTrigger with no UserId, meaning "any user logs on",
 * and registering that is an all-users change the Task Scheduler refuses for a
 * standard account — the create fails with "ERROR: Access is denied." even
 * when /RU names the caller, because /RU sets the run-as principal, not the
 * trigger scope. Registering from XML lets the trigger carry a UserId, which
 * scopes it to this account and needs no elevation.
 *
 * ExecutionTimeLimit must be PT0S (unlimited): schtasks would have defaulted to
 * PT72H and killed the supervisor after three days of uptime.
 *
 * Priority must be 5 (normal), not the Task Scheduler's default 7. Priority 7 starts the
 * process below normal on CPU *and* at memory priority 2 and I/O priority Low, and every
 * child inherits that. Windows then trims the server's pages first and reads them back
 * at the lowest I/O priority, so the event loop sat in a page-in for 20-60s at a time on
 * an idle machine — long enough for the supervisor's health check to kill the server.
 * `process-priority.ts` also raises a running process, which covers tasks registered
 * before this changed.
 */
export function generateTaskXml(vbsPath: string, userId = getCurrentWindowsUserId()): string {
  const user = escapeXml(userId);
  return `<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>PPM - starts PPM at logon, and again within 2 minutes if it went down</Description>
    <URI>\\${TASK_NAME}</URI>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>${user}</UserId>
    </LogonTrigger>
    <TimeTrigger>
      <Repetition>
        <Interval>PT2M</Interval>
        <StopAtDurationEnd>false</StopAtDurationEnd>
      </Repetition>
      <StartBoundary>2026-01-01T00:00:00</StartBoundary>
      <Enabled>true</Enabled>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>${user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>wscript.exe</Command>
      <Arguments>"${escapeXml(vbsPath)}"</Arguments>
    </Exec>
  </Actions>
</Task>
`;
}

/** Build schtasks command to create the At-logon task from XML (no admin) */
export function buildSchtasksCreateCommand(xmlPath: string): string[] {
  return [
    "schtasks", "/Create",
    "/TN", TASK_NAME,
    "/XML", xmlPath,
    "/F",
  ];
}

/** Build schtasks command to delete the PPM task */
export function buildSchtasksDeleteCommand(): string[] {
  return ["schtasks", "/Delete", "/TN", TASK_NAME, "/F"];
}

/** Build schtasks command to query the PPM task */
export function buildSchtasksQueryCommand(): string[] {
  return ["schtasks", "/Query", "/TN", TASK_NAME];
}

// ─── Helpers ────────────────────────────────────────────────────────────

/** Escape special XML characters */
function escapeXml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&apos;");
}

/** Escape a string for shell usage (wrap in quotes if contains spaces) */
function shellEscape(s: string): string {
  if (/["\s]/.test(s)) return `"${s.replace(/"/g, '\\"')}"`;
  return s;
}

export { PLIST_LABEL, TASK_NAME };
