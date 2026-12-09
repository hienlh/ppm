import { describe, test, expect, beforeEach, afterEach, mock } from "bun:test";
import {
  generatePlist,
  generateSystemdService,
  generateVbsWrapper,
  encodeVbsFile,
  buildWatchdogCommand,
  buildRegDeleteCommand,
  buildSchtasksCreateCommand,
  generateTaskXml,
  getCurrentWindowsUserId,
  getTaskXmlPath,
  buildSchtasksDeleteCommand,
  buildSchtasksQueryCommand,
  buildExecCommand,
  buildLaunchdPath,
  getPlistPath,
  getServicePath,
  getVbsPath,
  PLIST_LABEL,
  TASK_NAME,
  isCompiledBinary,
  resolveBunPath,
} from "../../../src/services/autostart-generator.ts";
import { join, resolve } from "node:path";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";

const isWindows = process.platform === "win32";

const TEST_CONFIG = {
  port: 3210,
  host: "0.0.0.0",
  share: false,
};

const TEST_CONFIG_WITH_SHARE = {
  ...TEST_CONFIG,
  share: true,
  profile: "dev",
};

// ─── Plist (macOS launchd) ──────────────────────────────────────────────

describe("generatePlist", () => {
  test("returns valid XML plist structure", () => {
    const plist = generatePlist(TEST_CONFIG);
    expect(plist).toStartWith('<?xml version="1.0"');
    expect(plist).toContain("<!DOCTYPE plist");
    expect(plist).toContain("<plist version=\"1.0\">");
    expect(plist).toContain("</plist>");
  });

  test("includes correct label", () => {
    const plist = generatePlist(TEST_CONFIG);
    expect(plist).toContain(`<string>${PLIST_LABEL}</string>`);
  });

  test("includes RunAtLoad true", () => {
    const plist = generatePlist(TEST_CONFIG);
    expect(plist).toContain("<key>RunAtLoad</key>");
    expect(plist).toContain("<true/>");
  });

  test("includes unconditional KeepAlive true", () => {
    const plist = generatePlist(TEST_CONFIG);
    expect(plist).toContain("<key>KeepAlive</key>");
    expect(plist).toContain("<true/>");
    expect(plist).not.toContain("<key>SuccessfulExit</key>");
  });

  test("does not abandon the process group", () => {
    // AbandonProcessGroup let the server and its Claude SDK children outlive the
    // supervisor holding the listening socket, so the next supervisor fell back
    // to another port and ran as a duplicate. Upgrades now exit and let
    // KeepAlive restart us, so there is nothing left to protect.
    const plist = generatePlist(TEST_CONFIG);
    expect(plist).not.toContain("<key>AbandonProcessGroup</key>");
  });

  test("uses absolute paths for log files (no ~ or $HOME)", () => {
    const plist = generatePlist(TEST_CONFIG);
    expect(plist).not.toContain("$HOME");
    expect(plist).not.toContain("~");
    // StandardOutPath and StandardErrorPath should have absolute paths (/ on unix, C:\ on Windows)
    expect(plist).toContain("<key>StandardOutPath</key>");
    expect(plist).toContain("ppm-launchd.log</string>");
    expect(plist).toContain("<key>StandardErrorPath</key>");
  });

  test("log path points to ~/.ppm/ppm-launchd.log", () => {
    const plist = generatePlist(TEST_CONFIG);
    expect(plist).toContain("ppm-launchd.log");
  });

  test("includes ProgramArguments with port and host", () => {
    const plist = generatePlist(TEST_CONFIG);
    expect(plist).toContain("<string>__supervise__</string>");
    expect(plist).toContain("<string>3210</string>");
    expect(plist).toContain("<string>0.0.0.0</string>");
  });

  test("includes ThrottleInterval to prevent restart thrashing", () => {
    const plist = generatePlist(TEST_CONFIG);
    expect(plist).toContain("<key>ThrottleInterval</key>");
    expect(plist).toContain("<integer>10</integer>");
  });

  test("includes WorkingDirectory pointing to ~/.ppm", () => {
    const plist = generatePlist(TEST_CONFIG);
    expect(plist).toContain("<key>WorkingDirectory</key>");
    expect(plist).toContain(".ppm</string>");
  });

  test("carries the invoking shell's PATH into the launchd job", () => {
    // launchd's default PATH lacks bun/homebrew; every macOS `ppm start` runs
    // under launchd now, so the plist must hand over what the shell had.
    const plist = generatePlist(TEST_CONFIG);
    expect(plist).toContain("<key>EnvironmentVariables</key>");
    expect(plist).toContain("<key>PATH</key>");
    expect(plist).toContain("/usr/bin:/bin");
  });

});

describe("buildLaunchdPath", () => {
  test("prepends bun dir, keeps shell PATH order, appends defaults, dedupes", () => {
    const path = buildLaunchdPath("/opt/homebrew/bin:/Users/me/.nvm/bin:/usr/bin");
    const parts = path.split(":");
    expect(parts.indexOf("/opt/homebrew/bin")).toBeLessThan(parts.indexOf("/Users/me/.nvm/bin"));
    expect(parts).toContain("/usr/sbin");
    expect(parts.filter((p) => p === "/opt/homebrew/bin")).toHaveLength(1);
    expect(parts.filter((p) => p === "/usr/bin")).toHaveLength(1);
    expect(parts).not.toContain("");
  });

  test("falls back to the standard dirs when the shell has no PATH", () => {
    const parts = buildLaunchdPath(undefined).split(":");
    for (const dir of ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"]) {
      expect(parts).toContain(dir);
    }
    expect(parts).not.toContain("");
  });
});

// ─── Systemd (Linux) ───────────────────────────────────────────────────

describe("generateSystemdService", () => {
  test("includes [Unit] section with network dependency", () => {
    const service = generateSystemdService(TEST_CONFIG);
    expect(service).toContain("[Unit]");
    expect(service).toContain("After=network-online.target");
    expect(service).toContain("Wants=network-online.target");
  });

  test("includes [Service] section with ExecStart", () => {
    const service = generateSystemdService(TEST_CONFIG);
    expect(service).toContain("[Service]");
    expect(service).toContain("ExecStart=");
    expect(service).toContain("__supervise__");
    expect(service).toContain("3210");
  });

  test("includes restart policy", () => {
    const service = generateSystemdService(TEST_CONFIG);
    expect(service).toContain("Restart=always");
    expect(service).toContain("RestartSec=3");
  });

  test("includes [Install] section with default.target", () => {
    const service = generateSystemdService(TEST_CONFIG);
    expect(service).toContain("[Install]");
    expect(service).toContain("WantedBy=default.target");
  });

  test("includes Type=notify with NotifyAccess=all (sd_notify + MAINPID handoff on upgrade)", () => {
    const service = generateSystemdService(TEST_CONFIG);
    expect(service).toContain("Type=notify");
    expect(service).toContain("NotifyAccess=all");
    expect(service).not.toContain("Type=simple");
  });

  test("includes WorkingDirectory", () => {
    const service = generateSystemdService(TEST_CONFIG);
    expect(service).toContain("WorkingDirectory=");
    expect(service).toContain(".ppm");
  });

  test("includes description and documentation", () => {
    const service = generateSystemdService(TEST_CONFIG);
    expect(service).toContain("Description=PPM");
    expect(service).toContain("Documentation=https://github.com/hienlh/ppm");
  });

  test("puts bun on PATH even when PPM itself is a compiled binary", () => {
    // A systemd user unit inherits a PATH without ~/.bun/bin, and the extension installer
    // spawns bare `bun add` / `bun remove`. Deriving the PATH line from *how PPM was started*
    // dropped it for every compiled install, so installing or searching extensions failed with
    // `Executable not found in $PATH: "bun"` — while the launchd plist carried a PATH through.
    //
    // The compiled branch has to be forced: under `bun test` execPath is always bun, so
    // `isCompiledBinary()` is false and the broken path is never reached by a plain call.
    const real = process.execPath;
    Object.defineProperty(process, "execPath", { value: "/opt/ppm/ppm", configurable: true });
    try {
      expect(isCompiledBinary()).toBe(true);
      const service = generateSystemdService(TEST_CONFIG);
      const line = service.split("\n").find((l) => l.startsWith('Environment="PATH='));
      expect(line).toBeDefined();
      expect(line).toContain(resolve(resolveBunPath(), ".."));
    } finally {
      Object.defineProperty(process, "execPath", { value: real, configurable: true });
    }
  });
});

// ─── VBS Wrapper (Windows) ──────────────────────────────────────────────

describe("generateVbsWrapper", () => {
  test("creates WScript.Shell object", () => {
    const vbs = generateVbsWrapper();
    expect(vbs).toContain('CreateObject("WScript.Shell")');
  });

  test("uses Run method with hidden window flag (0)", () => {
    const vbs = generateVbsWrapper();
    expect(vbs).toContain(", 0, False");
  });

  test("runs the watchdog check, not the supervisor directly", () => {
    // The task fires every 2 minutes: each run must check and exit, never start a second supervisor.
    const vbs = generateVbsWrapper();
    expect(vbs).toContain("__ensure_supervisor__");
    expect(vbs).not.toContain("__supervise__");
  });

  test("quotes the executable and passes the arguments", () => {
    const vbs = generateVbsWrapper(["C:\\b\\bun.exe", "run", "C:\\p\\index.ts", "__ensure_supervisor__"]);
    expect(vbs).toContain('objShell.Run """C:\\\\b\\\\bun.exe"" run C:\\p\\index.ts __ensure_supervisor__", 0, False');
  });

  test("quotes an argument with a space (an npm install under a user name like 'Games Room')", () => {
    const vbs = generateVbsWrapper([
      "C:\\Users\\Games Room\\.bun\\bin\\bun.exe", "run",
      "C:\\Users\\Games Room\\.bun\\install\\global\\node_modules\\@hienlh\\ppm\\src\\index.ts",
      "__ensure_supervisor__",
    ]);
    // VBScript doubles each quote inside its string literal.
    expect(vbs).toContain(
      ' run ""C:\\Users\\Games Room\\.bun\\install\\global\\node_modules\\@hienlh\\ppm\\src\\index.ts"" __ensure_supervisor__", 0, False',
    );
  });

  test("is written as UTF-16LE with a BOM, which Windows Script Host reads whatever the code page", () => {
    const bytes = encodeVbsFile("Run \"C:\\Users\\Hiền\"");
    expect([...bytes.subarray(0, 2)]).toEqual([0xff, 0xfe]);
    expect(bytes.subarray(2).toString("utf16le")).toBe("Run \"C:\\Users\\Hiền\"");
  });

  // A user folder with a space ("Games Room"), and one outside the ANSI code page ("Hiền",
  // "O’Brien", an emoji): a wrapper read without a BOM handed wscript a mangled path.
  test.skipIf(process.platform !== "win32").each([["ppm vbs test "], ["ppm vbs Hiền O’Brien 😀 "]])(
    "on Windows, the wrapper hands bun the script path intact (%s)", async (prefix) => {
    const dir = mkdtempSync(join(tmpdir(), prefix));
    const script = join(dir, "probe script.ts");
    const out = join(dir, "argv.json");
    const vbsPath = join(dir, "run-ppm.vbs");
    writeFileSync(script, `require("node:fs").writeFileSync(process.argv[2], JSON.stringify(process.argv.slice(3)));\n`);
    try {
      writeFileSync(vbsPath, encodeVbsFile(generateVbsWrapper([process.execPath, "run", script, out, "__ensure_supervisor__"])));
      const r = Bun.spawnSync({ cmd: ["wscript.exe", "//B", "//Nologo", vbsPath], stdout: "ignore", stderr: "ignore" });
      expect(r.exitCode).toBe(0);
      const deadline = Date.now() + 20_000;
      while (!existsSync(out) && Date.now() < deadline) await Bun.sleep(100);
      expect(JSON.parse(readFileSync(out, "utf8"))).toEqual(["__ensure_supervisor__"]);
    } finally {
      try { rmSync(dir, { recursive: true, force: true }); } catch { /* bun may still be exiting */ }
    }
  }, 30_000);
});

describe("buildWatchdogCommand", () => {
  test("runs the CLI entry with the watchdog sentinel", () => {
    const cmd = buildWatchdogCommand();
    expect(cmd[cmd.length - 1]).toBe("__ensure_supervisor__");
    if (!isCompiledBinary()) expect(cmd.some((a) => a.endsWith("index.ts"))).toBe(true);
  });
});

// ─── Windows Task Scheduler commands ────────────────────────────────────

describe("buildSchtasksCreateCommand", () => {
  test("uses schtasks /Create with task name", () => {
    const cmd = buildSchtasksCreateCommand("C:\\path\\ppm-task.xml");
    expect(cmd[0]).toBe("schtasks");
    expect(cmd).toContain("/Create");
    const tnIdx = cmd.indexOf("/TN");
    expect(tnIdx).toBeGreaterThan(-1);
    expect(cmd[tnIdx + 1]).toBe(TASK_NAME);
  });

  test("registers from the XML definition and includes force flag", () => {
    const cmd = buildSchtasksCreateCommand("C:\\custom\\ppm-task.xml");
    const xmlIdx = cmd.indexOf("/XML");
    expect(xmlIdx).toBeGreaterThan(-1);
    expect(cmd[xmlIdx + 1]).toBe("C:\\custom\\ppm-task.xml");
    expect(cmd).toContain("/F");
  });

  test("avoids /SC ONLOGON, which cannot scope the trigger to one user and so needs admin", () => {
    const cmd = buildSchtasksCreateCommand("C:\\path\\ppm-task.xml");
    expect(cmd).not.toContain("/SC");
    expect(cmd).not.toContain("ONLOGON");
  });
});

describe("generateTaskXml", () => {
  const USER = "MYPC\\alice";

  test("scopes the logon trigger to the given user so no elevation is needed", () => {
    const xml = generateTaskXml("C:\\path\\run-ppm.vbs", USER);
    expect(xml).toContain("<LogonTrigger>");
    expect(xml).toContain("<UserId>MYPC\\alice</UserId>");
  });

  test("runs as that user with an interactive, unelevated token", () => {
    const xml = generateTaskXml("C:\\path\\run-ppm.vbs", USER);
    expect(xml).toContain("<LogonType>InteractiveToken</LogonType>");
    expect(xml).toContain("<RunLevel>LeastPrivilege</RunLevel>");
  });

  test("repeats every 2 minutes, indefinitely, so a dead PPM comes back without anyone", () => {
    const xml = generateTaskXml("C:\\path\\run-ppm.vbs", USER);
    expect(xml).toContain("<TimeTrigger>");
    expect(xml).toContain("<Interval>PT2M</Interval>");
    expect(xml).not.toContain("<Duration>");
  });

  test("lifts the execution time limit so the supervisor is not killed after 72h", () => {
    const xml = generateTaskXml("C:\\path\\run-ppm.vbs", USER);
    expect(xml).toContain("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>");
  });

  test("runs at normal priority, not the scheduler's default 7", () => {
    // 7 also means memory priority 2 and I/O priority Low for the supervisor and every
    // child it spawns: the server's pages were trimmed first and read back at Low, and
    // its event loop stalled for up to a minute on an idle machine.
    const xml = generateTaskXml("C:\\path\\run-ppm.vbs", USER);
    expect(xml).toContain("<Priority>5</Priority>");
  });

  test("launches the VBS wrapper through wscript", () => {
    const xml = generateTaskXml("C:\\custom\\run.vbs", USER);
    expect(xml).toContain("<Command>wscript.exe</Command>");
    expect(xml).toContain('<Arguments>"C:\\custom\\run.vbs"</Arguments>');
  });

  test("declares the UTF-16 encoding Task Scheduler requires", () => {
    const xml = generateTaskXml("C:\\path\\run-ppm.vbs", USER);
    expect(xml.startsWith('<?xml version="1.0" encoding="UTF-16"?>')).toBe(true);
  });

  test("escapes XML metacharacters in the path", () => {
    const xml = generateTaskXml("C:\\a&b\\run.vbs", USER);
    expect(xml).toContain("C:\\a&amp;b\\run.vbs");
  });
});

describe("getCurrentWindowsUserId", () => {
  const saved = {
    user: process.env.USERNAME,
    domain: process.env.USERDOMAIN,
    computer: process.env.COMPUTERNAME,
  };
  const restore = (key: "USERNAME" | "USERDOMAIN" | "COMPUTERNAME", value: string | undefined) => {
    if (value === undefined) delete process.env[key];
    else process.env[key] = value;
  };
  afterEach(() => {
    restore("USERNAME", saved.user);
    restore("USERDOMAIN", saved.domain);
    restore("COMPUTERNAME", saved.computer);
  });

  test("joins domain and user", () => {
    process.env.USERNAME = "alice";
    process.env.USERDOMAIN = "MYPC";
    expect(getCurrentWindowsUserId()).toBe("MYPC\\alice");
  });

  test("prefers the account name Windows reports over a workgroup in USERDOMAIN (SSH on a workgroup machine)", () => {
    process.env.USERNAME = "Games Room";
    process.env.USERDOMAIN = "WORKGROUP";
    process.env.COMPUTERNAME = "MININT-HQAFGNS";
    expect(getCurrentWindowsUserId("MININT-HQAFGNS\\Games Room")).toBe("MININT-HQAFGNS\\Games Room");
    expect(generateTaskXml("C:\\x\\run-ppm.vbs", getCurrentWindowsUserId("MININT-HQAFGNS\\Games Room")))
      .not.toContain("WORKGROUP");
  });

  test("falls back to the environment when the account name is unknown", () => {
    process.env.USERNAME = "alice";
    process.env.USERDOMAIN = "MYPC";
    expect(getCurrentWindowsUserId(undefined)).toBe("MYPC\\alice");
    expect(getCurrentWindowsUserId("alice")).toBe("MYPC\\alice");
  });

  test("falls back to the computer name when no domain is set", () => {
    process.env.USERNAME = "alice";
    delete process.env.USERDOMAIN;
    process.env.COMPUTERNAME = "BOX";
    expect(getCurrentWindowsUserId()).toBe("BOX\\alice");
  });

  test("returns the bare user name when neither is set", () => {
    process.env.USERNAME = "alice";
    delete process.env.USERDOMAIN;
    delete process.env.COMPUTERNAME;
    expect(getCurrentWindowsUserId()).toBe("alice");
  });
});

describe("getTaskXmlPath", () => {
  test("returns a path in ~/.ppm/", () => {
    const p = getTaskXmlPath();
    expect(p).toContain(".ppm");
    expect(p).toContain("ppm-task.xml");
  });
});

describe("buildSchtasksDeleteCommand", () => {
  test("uses schtasks /Delete with task name and force", () => {
    const cmd = buildSchtasksDeleteCommand();
    expect(cmd[0]).toBe("schtasks");
    expect(cmd).toContain("/Delete");
    expect(cmd).toContain(TASK_NAME);
    expect(cmd).toContain("/F");
  });
});

describe("buildSchtasksQueryCommand", () => {
  test("uses schtasks /Query with task name", () => {
    const cmd = buildSchtasksQueryCommand();
    expect(cmd[0]).toBe("schtasks");
    expect(cmd).toContain("/Query");
    expect(cmd).toContain(TASK_NAME);
  });
});

describe("buildRegDeleteCommand (legacy cleanup)", () => {
  test("uses reg delete with correct key and value", () => {
    const cmd = buildRegDeleteCommand();
    expect(cmd[0]).toBe("reg");
    expect(cmd[1]).toBe("delete");
    expect(cmd).toContain(TASK_NAME);
    expect(cmd).toContain("/f");
  });
});

// ─── buildExecCommand ───────────────────────────────────────────────────

describe("buildExecCommand", () => {
  test("includes __supervise__ marker", () => {
    const cmd = buildExecCommand(TEST_CONFIG);
    expect(cmd).toContain("__supervise__");
  });

  test("includes port and host", () => {
    const cmd = buildExecCommand(TEST_CONFIG);
    expect(cmd).toContain("3210");
    expect(cmd).toContain("0.0.0.0");
  });

  test("includes profile when provided", () => {
    const cmd = buildExecCommand(TEST_CONFIG_WITH_SHARE);
    expect(cmd).toContain("dev");
  });

  test("first element is an absolute path", () => {
    const cmd = buildExecCommand(TEST_CONFIG);
    // Unix: starts with /, Windows: starts with drive letter (C:\)
    expect(cmd[0]).toMatch(isWindows ? /^[A-Z]:\\/i : /^\//);
  });

  test("does not include __serve__", () => {
    const cmd = buildExecCommand(TEST_CONFIG);
    expect(cmd).not.toContain("__serve__");
  });

  test("includes --share flag when share is true", () => {
    const cmd = buildExecCommand(TEST_CONFIG_WITH_SHARE);
    expect(cmd).toContain("--share");
  });

  test("omits --share flag when share is false", () => {
    const cmd = buildExecCommand(TEST_CONFIG);
    expect(cmd).not.toContain("--share");
  });

  test("points to supervisor.ts script for bun runtime", () => {
    // When running under bun test, isCompiledBinary() returns false
    const cmd = buildExecCommand(TEST_CONFIG);
    const scriptArg = cmd.find((a) => a.endsWith(".ts"));
    expect(scriptArg).toBeDefined();
    expect(scriptArg).toContain("supervisor.ts");
    expect(scriptArg).not.toContain("server");
  });
});

// ─── Path helpers ───────────────────────────────────────────────────────

describe("path helpers", () => {
  test("getPlistPath contains LaunchAgents and plist label", () => {
    const p = getPlistPath();
    expect(p).toContain("LaunchAgents");
    expect(p).toContain(PLIST_LABEL);
    expect(p).toEndWith(".plist");
  });

  test("getServicePath contains systemd user dir", () => {
    const p = getServicePath();
    expect(p).toContain("systemd");
    expect(p).toContain("user");
    expect(p).toEndWith("ppm.service");
  });

  test("getVbsPath returns path in ~/.ppm/", () => {
    const p = getVbsPath();
    expect(p).toContain(".ppm");
    expect(p).toEndWith("run-ppm.vbs");
  });
});

// ─── isCompiledBinary ───────────────────────────────────────────────────

describe("isCompiledBinary", () => {
  test("returns boolean", () => {
    const result = isCompiledBinary();
    expect(typeof result).toBe("boolean");
  });

  // When running tests via bun, execPath contains "bun"
  test("returns false when running under bun test", () => {
    expect(isCompiledBinary()).toBe(false);
  });
});

// ─── Constants ──────────────────────────────────────────────────────────

describe("constants", () => {
  test("PLIST_LABEL follows reverse-DNS convention", () => {
    expect(PLIST_LABEL).toMatch(/^[a-z]+\.[a-z]+\.[a-z]+$/);
  });

  test("TASK_NAME is a simple string", () => {
    expect(TASK_NAME).toBe("PPM");
  });
});
