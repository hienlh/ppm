// Runs the Windows Remote Desktop helper's script builders and pure helpers through the TypeScript reference
// (~/Projects/ppm, local/test) and prints what they produce. The scripts are what Windows runs and what the bootstrap
// pins by hash, so the Rust port (ppm-server/src/remote_desktop/win32_helper/) must rebuild every one byte for byte.
// Usage: PPM_HOME=$(mktemp -d) bun win-helper-trace.ts win-helper-traces/scripts.golden.json
// (written to the file named, since the config service logs to stdout while the reference loads)
const REF = "/home/thawngho/Projects/ppm";
process.env.ProgramFiles = "C:\\Program Files";
process.env.SystemRoot = "C:\\Windows";
await import(REF + "/tests/test-setup.ts");
const H = REF + "/src/services/remote-desktop/win32-helper/";
const ps = await import(H + "powershell-text.ts");
const paths = await import(H + "helper-paths.ts");
const inst = await import(H + "install-script.ts");
const plan = (await import(H + "helper-install-plan.ts")).helperInstallPlan();
const vdd = await import(H + "vdd-scripts.ts");
const cat = await import(H + "vdd-catalog.ts");
const safety = await import(H + "virtual-display-safety-script.ts");
const monitor = await import(H + "hardware-monitor-count.ts");
const notice = await import(H + "rescue-notice.ts");
const mode = await import(H + "virtual-display-mode.ts");
const service = await import(H + "helper-service.ts");
const lease = await import(H + "virtual-display-lease.ts");

const SID = "S-1-5-21-1111111111-2222222222-3333333333-1001";
const STAGE = "C:\\Users\\pc\\.ppm\\remote-desktop-helper";
const helperText = plan.buildHelper(SID);
const install = inst.buildInstallScript({ userSid: SID, actions: plan.actions, extraSteps: plan.installSteps });
const uninstall = inst.buildUninstallScript({ actions: plan.actions, extraSteps: plan.uninstallSteps });
const payloads = [
  { variable: "HelperBytes", path: STAGE + "\\helper.ps1", sha256: "a".repeat(64) },
  { variable: "VddZipBytes", path: STAGE + "\\" + cat.VDD_ZIP_NAME, sha256: cat.VDD_ZIP_SHA256 },
];
const script = { variable: "ScriptBytes", path: STAGE + "\\install.ps1", sha256: "b".repeat(64) };
const bootstrap = inst.buildBootstrap(payloads, script);
const launcher = inst.buildElevationLauncher(paths.powershellExe(), ps.encodePowerShell(bootstrap));
const hp = paths.helperPaths();

const quotes = ["plain", "O'Brien", "C:\\Users\\O\u2019Brien", "\u2018a\u201Bb\u201Ac", ""];
const sids = [SID, "S-1-5-18", "S-1-5-21-1-2-3", "S-1-5-21-1-2-3-4-5", "S-1-5-21-12345678901-1-2-3", "S-1-5-32-544"];
const whoami = ["\"host\\pc\",\"" + SID + "\"\r\n", "\"d\\a \"\"b\"\"\",\"" + SID + "\"", "\"host\\SYSTEM\",\"S-1-5-18\"", "", "\r\n\r\n", "garbage"];
const now = Date.parse("2026-11-26T12:00:00Z");
const ran = "Safety net ran: ";
const runs = [
  { action: "Rescue", ok: true, message: ran + "DisplayOn was not confirmed in time. Turned the virtual display on for the session at this PC.", at: "2026-11-26T11:00:00Z" },
  { action: "Rescue", ok: true, message: ran + "Reattach was not confirmed in time. No virtual display driver to turn on.", at: "2026-11-26T11:00:00Z" },
  { action: "Rescue", ok: true, message: ran + "Reattach was not confirmed in time. The session at this PC has a screen.", at: "2026-11-26T11:00:00Z" },
  { action: "Rescue", ok: true, message: "Not due yet.", at: "2026-11-26T11:00:00Z" },
  { action: "Confirm", ok: true, message: ran + "Turned the virtual display on", at: "2026-11-26T11:00:00Z" },
  { action: "Rescue", ok: false, message: ran + "Turned the virtual display on", at: "2026-11-26T11:00:00Z" },
  { action: "Rescue", ok: true, message: ran + "Turned the virtual display on", at: "2026-11-25T11:00:00Z" },
  { action: "Rescue", ok: true, message: ran + "Turned the virtual display on", at: "2026-11-25T12:00:00.000Z" },
  { action: "Rescue", ok: true, message: ran + "Turned the virtual display on", at: "not a date" },
  { action: "Rescue", ok: true, message: 5, at: "2026-11-26T11:00:00Z" },
  null,
];
const modeSets = [
  [{ width: 800, height: 600, refresh: 30 }, { width: 1366, height: 768, refresh: 60 }, { width: 1920, height: 1080, refresh: 30 }, { width: 1920, height: 1080, refresh: 60 }, { width: 1920, height: 1080, refresh: 144 }, { width: 3840, height: 2160, refresh: 60 }],
  [{ width: 800, height: 600, refresh: 60 }, { width: 1366, height: 768, refresh: 30 }, { width: 1366, height: 768, refresh: 60 }, { width: 2560, height: 1440, refresh: 60 }],
  [{ width: 1920, height: 1200, refresh: 60 }, { width: 1600, height: 900, refresh: 60 }, { width: 1440, height: 1000, refresh: 75 }],
  [{ width: 2560, height: 1440, refresh: 60 }],
  [],
];

const { writeFileSync } = await import("node:fs");
writeFileSync(process.argv[2]!, JSON.stringify({
  constants: {
    helperVersion: paths.HELPER_VERSION, minUsable: paths.MIN_USABLE_HELPER_VERSION, actions: paths.HELPER_ACTIONS,
    ppmActions: paths.PPM_HELPER_ACTIONS, rescueMinutes: paths.RESCUE_MINUTES, rateWindow: paths.RATE_WINDOW_MINUTES,
    rateLimits: paths.RATE_LIMITS, taskFolder: paths.TASK_FOLDER, taskNames: paths.HELPER_ACTIONS.map(paths.taskName),
    powershell: paths.powershellExe(), schtasks: paths.schtasksExe(), whoami: paths.whoamiExe(),
    installDir: hp.installDir, helperScript: hp.helperScript, stateDir: hp.stateDir,
    installRecord: hp.installRecord, lastRun: hp.lastRun, log: hp.log,
    exits: [inst.EXIT_OK, inst.EXIT_PAYLOAD_CHANGED, inst.EXIT_INSTALL_FAILED, inst.EXIT_ELEVATION_REFUSED],
    systemSddl: inst.SYSTEM_ONLY_SDDL, userSddl: inst.userTaskSddl(SID),
    vdd: { version: cat.VDD_VERSION, url: cat.VDD_ZIP_URL, sha: cat.VDD_ZIP_SHA256, name: cat.VDD_ZIP_NAME },
    pending: service.PENDING_MESSAGE, answerWaitMs: service.ANSWER_WAIT_MS, lateMs: service.LATE_ANSWER_MS,
    keptOn: safety.KEPT_ON_MESSAGE, notRemoved: vdd.NOT_REMOVED_MESSAGE, noticeMaxAge: notice.RESCUE_NOTICE_MAX_AGE_MS,
    lease: { idle: lease.IDLE_MS, grace: lease.GRACE_MS, retry: lease.RETRY_MS }, modeFlags: mode.MODE_CHANGE_FLAGS,
  },
  scripts: {
    helper: helperText, install, uninstall, bootstrap, launcher, monitorQuery: monitor.HARDWARE_MONITOR_QUERY,
    vddInstall: plan.installSteps, vddUninstall: plan.uninstallSteps, findDevices: safety.FIND_DEVICES,
  },
  pure: {
    quotes: quotes.map((q) => [q, ps.psQuote(q)]),
    encoded: ps.encodePowerShell("Write-Output 'h\u00e9'"),
    sids: sids.map((s) => [s, ps.isUserSid(s)]),
    whoami: whoami.map((w) => [w, ps.parseWhoamiUserCsv(w)]),
    notices: runs.map((r) => notice.rescueNoticeFrom(r, now)),
    modes: modeSets.map((m) => mode.chooseVirtualDisplayMode(m)),
  },
}, null, 1) + "\n");
process.exit(0);
