// Paired TS==Rust contract for Family (2): autostart generate & register across
// Linux (systemd), macOS (launchd), and Windows (VBS + Task Scheduler XML at Priority 5).
//
// Runs strictly inside bwrap against synthetic $HOME directories and fake OS tools on PATH.
// Never touches the real host's service managers or ~/.ppm.
import {
  chmodSync,
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";

const BUN = "/tools/bun";
const RS_BIN = "/tools/ppm-server";
const SCRATCH = "/scratch";

let passed = 0;
let failed = 0;

function pass(msg) {
  passed++;
  console.log(`PASS ${msg}`);
}

function fail(msg, detail) {
  failed++;
  console.error(`FAIL ${msg}${detail ? `: ${detail}` : ""}`);
}

function assert(cond, msg, detail) {
  if (cond) pass(msg);
  else fail(msg, detail);
}

function deepEq(a, b) {
  return JSON.stringify(a) === JSON.stringify(b);
}

function writeFakeBinDir(dir, logFile) {
  mkdirSync(dir, { recursive: true });
  const writeShim = (name, body) => {
    const p = join(dir, name);
    writeFileSync(p, `#!/bin/sh\n${body}\n`);
    chmodSync(p, 0o755);
  };

  writeShim(
    "systemctl",
    `printf '%s\\n' "systemctl $*" >> "${logFile}"
mode="\${FAKE_SYSTEMCTL_MODE:-ok}"
case "$*" in
  *"daemon-reload"*)
    [ "$mode" = "fail-reload" ] && { echo "daemon-reload boom" >&2; exit 1; }
    exit 0
    ;;
  *"enable ppm.service"*)
    [ "$mode" = "fail-enable" ] && { echo "enable boom" >&2; exit 1; }
    exit 0
    ;;
  *"start ppm.service"*)
    [ "$mode" = "fail-start" ] && { echo "start boom" >&2; exit 1; }
    exit 0
    ;;
  *"is-enabled ppm.service"*)
    printf '%s\\n' "\${FAKE_SYSTEMCTL_ENABLED:-enabled}"
    [ "\${FAKE_SYSTEMCTL_ENABLED:-enabled}" = "enabled" ] && exit 0 || exit 1
    ;;
  *"is-active ppm.service"*)
    printf '%s\\n' "\${FAKE_SYSTEMCTL_ACTIVE:-active}"
    [ "\${FAKE_SYSTEMCTL_ACTIVE:-active}" = "active" ] && exit 0 || exit 1
    ;;
  *)
    exit 0
    ;;
esac`,
  );

  writeShim(
    "loginctl",
    `printf '%s\\n' "loginctl $*" >> "${logFile}"
exit 0`,
  );

  writeShim(
    "launchctl",
    `printf '%s\\n' "launchctl $*" >> "${logFile}"
mode="\${FAKE_LAUNCHCTL_MODE:-ok}"
case "$1" in
  bootstrap)
    [ "$mode" = "fail-all" ] || [ "$mode" = "fail-bootstrap" ] && { echo "bootstrap denied" >&2; exit 1; }
    exit 0
    ;;
  load)
    [ "$mode" = "fail-all" ] && { echo "load denied" >&2; exit 1; }
    exit 0
    ;;
  list)
    if [ "\${FAKE_LAUNCHCTL_LOADED:-yes}" = "yes" ]; then
      printf '12345\\t0\\tcom.hienlh.ppm\\n'
    fi
    exit 0
    ;;
  *)
    exit 0
    ;;
esac`,
  );

  writeShim(
    "schtasks",
    `printf '%s\\n' "schtasks $*" >> "${logFile}"
mode="\${FAKE_SCHTASKS_MODE:-ok}"
case "$1" in
  /Create)
    [ "$mode" = "fail-create" ] && { echo "Access is denied." >&2; exit 1; }
    exit 0
    ;;
  /Query)
    if [ "\${FAKE_SCHTASKS_EXISTS:-yes}" = "yes" ]; then
      printf 'TaskName: \\\\PPM\\nStatus: Ready\\n'
      exit 0
    fi
    echo "ERROR: The system cannot find the file specified." >&2
    exit 1
    ;;
  *)
    exit 0
    ;;
esac`,
  );

  writeShim(
    "reg",
    `printf '%s\\n' "reg $*" >> "${logFile}"
exit 0`,
  );
}

function readCalls(logFile) {
  if (!existsSync(logFile)) return [];
  return readFileSync(logFile, "utf-8")
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean);
}

function runCmd(cmd, env) {
  const proc = Bun.spawnSync({
    cmd,
    env,
    stdout: "pipe",
    stderr: "pipe",
    timeout: 5000,
  });
  return {
    exitCode: proc.exitCode ?? 124,
    stdout: proc.stdout.toString(),
    stderr: proc.stderr.toString(),
  };
}

/** Run a TS autostart operation in a fresh bun subprocess with controlled platform + HOME + PATH. */
function runTsOp({ targetPlatform, home, envExtra = {}, op, payload = {} }) {
  const script = `
    Object.defineProperty(process, "platform", { value: ${JSON.stringify(targetPlatform)}, configurable: true });
    if (${JSON.stringify(targetPlatform)} === "darwin" && !process.getuid) {
      process.getuid = () => 1000;
    }
    const reg = await import("/oracle/src/services/autostart-register.ts");
    const gen = await import("/oracle/src/services/autostart-generator.ts");
    const op = ${JSON.stringify(op)};
    const payload = ${JSON.stringify(payload)};
    if (op === "enable") {
      const res = await reg.enableAutoStart(payload.config, { skipStart: !!payload.skipStart });
      console.log(JSON.stringify({ ok: true, result: res }));
    } else if (op === "disable") {
      const res = await reg.disableAutoStart();
      console.log(JSON.stringify({ ok: true, result: res }));
    } else if (op === "status") {
      console.log(JSON.stringify(reg.getAutoStartStatus()));
    } else if (op === "stale") {
      console.log(JSON.stringify({
        linuxStale: reg.isAutoStartUnitStale(),
        staleWindowsConfig: reg.staleWindowsTaskConfig(),
      }));
    } else if (op === "vbs-sample") {
      console.log(JSON.stringify({
        vbs: gen.generateVbsWrapper(payload.cmd),
        userId: gen.getCurrentWindowsUserId(),
        schtasksCreate: gen.buildSchtasksCreateCommand(payload.xmlPath),
        schtasksDelete: gen.buildSchtasksDeleteCommand(),
        schtasksQuery: gen.buildSchtasksQueryCommand(),
        regDelete: gen.buildRegDeleteCommand(),
        taskVersion: gen.WINDOWS_TASK_VERSION,
      }));
    }
  `;
  const env = {
    HOME: home,
    USER: "tester",
    PATH: `/tools:/usr/bin`,
    ...envExtra,
  };
  const r = runCmd([BUN, "-e", script], env);
  let json = null;
  try {
    const lines = r.stdout.trim().split("\n").filter(Boolean);
    json = JSON.parse(lines[lines.length - 1]);
  } catch {}
  return { ...r, json };
}

/** Run Rust `ppm-server autostart ...` with controlled platform + HOME + PATH. */
function runRsOp({ targetPlatform, home, envExtra = {}, args }) {
  const env = {
    HOME: home,
    USER: "tester",
    PATH: `/tools:/usr/bin`,
    // Guard against pre-implementation binaries falling through to HTTP server bind.
    PPM_RS_PORT: "0",
    ...envExtra,
  };
  const r = runCmd([RS_BIN, "autostart", ...args, "--platform", targetPlatform], env);
  let json = null;
  try {
    const lines = r.stdout.trim().split("\n").filter(Boolean);
    json = JSON.parse(lines[lines.length - 1]);
  } catch {}
  return { ...r, json };
}

function normalizeText(text, home, dataSubdir) {
  return text
    .replaceAll(`${home}/${dataSubdir}`, "<DATA_DIR>")
    .replaceAll(`${home}\\${dataSubdir}`, "<DATA_DIR>")
    .replaceAll(home, "<HOME>")
    // Normalize compiled-binary vs bun-source ExecStart / ProgramArguments invocation
    .replace(
      /\/tools\/bun run \/oracle\/src\/services\/supervisor\.ts __supervise__/g,
      "<EXE> __supervise__",
    )
    .replace(/\/tools\/ppm-server __supervise__/g, "<EXE> __supervise__")
    .replace(
      /<string>\/tools\/bun<\/string>\n\s*<string>run<\/string>\n\s*<string>\/oracle\/src\/services\/supervisor\.ts<\/string>\n\s*<string>__supervise__<\/string>/g,
      "<string><EXE></string>\n        <string>__supervise__</string>",
    )
    .replace(
      /<string>\/tools\/ppm-server<\/string>\n\s*<string>__supervise__<\/string>/g,
      "<string><EXE></string>\n        <string>__supervise__</string>",
    );
}

function decodeUtf16LeWithBom(buf) {
  if (buf.length < 2 || buf[0] !== 0xff || buf[1] !== 0xfe) {
    return { hasBom: false, text: "" };
  }
  return {
    hasBom: true,
    text: Buffer.from(buf.subarray(2)).toString("utf16le"),
  };
}

// ─── 1. Linux systemd: enable, unit parity, status, skipStart, stale, disable ──
async function testLinux() {
  const tsHome = join(SCRATCH, "as-ts-linux");
  const rsHome = join(SCRATCH, "as-rs-linux");
  const tsBin = join(SCRATCH, "bin-ts-linux");
  const rsBin = join(SCRATCH, "bin-rs-linux");
  const tsLog = join(SCRATCH, "calls-ts-linux.log");
  const rsLog = join(SCRATCH, "calls-rs-linux.log");
  mkdirSync(tsHome, { recursive: true });
  mkdirSync(rsHome, { recursive: true });
  writeFakeBinDir(tsBin, tsLog);
  writeFakeBinDir(rsBin, rsLog);

  const cfg = { port: 8413, host: "127.0.0.1", share: true, profile: "dev", minimal: true };
  const tsEnv = { PATH: `${tsBin}:/tools:/usr/bin` };
  const rsEnv = { PATH: `${rsBin}:/tools:/usr/bin` };

  const tsEn = runTsOp({ targetPlatform: "linux", home: tsHome, envExtra: tsEnv, op: "enable", payload: { config: cfg } });
  const rsEn = runRsOp({
    targetPlatform: "linux",
    home: rsHome,
    envExtra: rsEnv,
    args: ["enable", "--port", "8413", "--host", "127.0.0.1", "--share", "--profile", "dev", "--minimal"],
  });

  const tsUnitPath = join(tsHome, ".config/systemd/user/ppm.service");
  const rsUnitPath = join(rsHome, ".config/systemd/user/ppm.service");
  const tsMetaPath = join(tsHome, ".ppm/autostart.json");
  const rsMetaPath = join(rsHome, ".ppm/autostart.json");

  assert(
    tsEn.exitCode === 0 && existsSync(tsUnitPath) && existsSync(tsMetaPath),
    "linux enable: TS writes ppm.service + autostart.json",
    `exit=${tsEn.exitCode} stderr=${tsEn.stderr}`,
  );
  assert(
    rsEn.exitCode === 0 && existsSync(rsUnitPath) && existsSync(rsMetaPath),
    "linux enable: Rust writes ppm.service + autostart.json",
    `exit=${rsEn.exitCode} stderr=${rsEn.stderr}`,
  );

  if (existsSync(tsUnitPath) && existsSync(rsUnitPath)) {
    const tsNorm = normalizeText(readFileSync(tsUnitPath, "utf-8"), tsHome, ".ppm");
    const rsNorm = normalizeText(readFileSync(rsUnitPath, "utf-8"), rsHome, ".ppm");
    // Documented deviation (ppm/274): Rust's PATH also has `~/.local/bin` (where Claude Code installs itself), then,
    // after the system folders, the rest of the caller's PATH (here the fake OS tools' folder).
    const tsPathLine = 'Environment="PATH=/tools:/usr/local/bin:/usr/bin:/bin"';
    const rsPathLine = `Environment="PATH=/tools:<HOME>/.local/bin:/usr/local/bin:/usr/bin:/bin:${rsBin}"`;
    // Documented deviation (ppm/138, G19): Rust runs the service in a dedicated `<DATA_DIR>/work` (created on enable)
    // instead of `<DATA_DIR>`, so an extension's working-folder root never exposes `ppm-rs.db` or its keys.
    const rsForParity = rsNorm.replace(rsPathLine, tsPathLine).replace("WorkingDirectory=<DATA_DIR>/work\n", "WorkingDirectory=<DATA_DIR>\n");
    assert(
      tsNorm === rsForParity &&
        rsNorm.includes("WorkingDirectory=<DATA_DIR>/work\n") &&
        existsSync(join(rsHome, ".ppm/work")) &&
        rsNorm.includes("Type=notify") &&
        rsNorm.includes("NotifyAccess=all") &&
        rsNorm.includes("Restart=always") &&
        rsNorm.includes("RestartSec=3") &&
        rsNorm.includes("TimeoutStartSec=60") &&
        rsNorm.includes("TimeoutStopSec=10") &&
        rsNorm.includes("KillMode=mixed") &&
        rsNorm.includes(`${rsPathLine}\n`) &&
        rsNorm.includes("ExecStart=<EXE> __supervise__ 8413 127.0.0.1 dev --share --minimal"),
      "linux unit: TS == Rust normalized byte-for-byte parity (with dedicated <DATA_DIR>/work)",
      `\n--- TS ---\n${tsNorm}\n--- RS ---\n${rsNorm}`,
    );
  } else {
    fail("linux unit: TS == Rust normalized byte-for-byte parity (with dedicated <DATA_DIR>/work)", "unit file missing");
  }

  const tsCalls = readCalls(tsLog);
  const rsCalls = readCalls(rsLog);
  assert(
    deepEq(tsCalls, rsCalls) &&
      rsCalls.includes("systemctl --user daemon-reload") &&
      rsCalls.includes("systemctl --user enable ppm.service") &&
      rsCalls.includes("systemctl --user start ppm.service") &&
      rsCalls.includes("loginctl enable-linger tester"),
    "linux enable commands: TS == Rust systemctl/loginctl sequence",
    `TS=${JSON.stringify(tsCalls)} RS=${JSON.stringify(rsCalls)}`,
  );

  // Status parity: enabled+active, enabled+inactive, missing systemctl
  const tsSt1 = runTsOp({ targetPlatform: "linux", home: tsHome, envExtra: tsEnv, op: "status" });
  const rsSt1 = runRsOp({ targetPlatform: "linux", home: rsHome, envExtra: rsEnv, args: ["status", "--json"] });
  const normStatus = (st, home) =>
    st ? { ...st, servicePath: st.servicePath ? st.servicePath.replace(home, "<HOME>") : null } : null;
  assert(
    tsSt1.json &&
      rsSt1.json &&
      deepEq(normStatus(tsSt1.json, tsHome), normStatus(rsSt1.json, rsHome)) &&
      rsSt1.json.enabled === true &&
      rsSt1.json.running === true &&
      rsSt1.json.platform === "linux (systemd)" &&
      rsSt1.json.details === "Enabled and running",
    "linux status (enabled+active): TS == Rust parity",
    `TS=${JSON.stringify(tsSt1.json)} RS=${JSON.stringify(rsSt1.json)}`,
  );

  const tsSt2 = runTsOp({
    targetPlatform: "linux",
    home: tsHome,
    envExtra: { ...tsEnv, FAKE_SYSTEMCTL_ACTIVE: "inactive" },
    op: "status",
  });
  const rsSt2 = runRsOp({
    targetPlatform: "linux",
    home: rsHome,
    envExtra: { ...rsEnv, FAKE_SYSTEMCTL_ACTIVE: "inactive" },
    args: ["status", "--json"],
  });
  assert(
    tsSt2.json &&
      rsSt2.json &&
      deepEq(normStatus(tsSt2.json, tsHome), normStatus(rsSt2.json, rsHome)) &&
      rsSt2.json.details === "Enabled but not running",
    "linux status (enabled+inactive): TS == Rust parity",
    `TS=${JSON.stringify(tsSt2.json)} RS=${JSON.stringify(rsSt2.json)}`,
  );

  // Missing systemctl on PATH must not crash
  const tsStMissing = runTsOp({ targetPlatform: "linux", home: tsHome, envExtra: { PATH: "/tools" }, op: "status" });
  const rsStMissing = runRsOp({ targetPlatform: "linux", home: rsHome, envExtra: { PATH: "/tools" }, args: ["status", "--json"] });
  assert(
    tsStMissing.exitCode === 0 &&
      rsStMissing.exitCode === 0 &&
      tsStMissing.json &&
      rsStMissing.json &&
      deepEq(normStatus(tsStMissing.json, tsHome), normStatus(rsStMissing.json, rsHome)) &&
      rsStMissing.json.enabled === false &&
      rsStMissing.json.running === false,
    "linux status (no systemctl on PATH): TS == Rust parity without crash",
    `TS=${JSON.stringify(tsStMissing.json)} RS=${JSON.stringify(rsStMissing.json)}`,
  );

  // Stale unit detection: fresh unit = false; missing Type=notify or Restart=on-failure = true
  const tsFreshStale = runTsOp({ targetPlatform: "linux", home: tsHome, envExtra: tsEnv, op: "stale" });
  const rsFreshStale = runRsOp({ targetPlatform: "linux", home: rsHome, envExtra: rsEnv, args: ["check-stale", "--json"] });
  if (existsSync(tsUnitPath)) writeFileSync(tsUnitPath, "[Service]\nType=simple\nRestart=on-failure\n");
  if (existsSync(rsUnitPath)) writeFileSync(rsUnitPath, "[Service]\nType=simple\nRestart=on-failure\n");
  const tsOldStale = runTsOp({ targetPlatform: "linux", home: tsHome, envExtra: tsEnv, op: "stale" });
  const rsOldStale = runRsOp({ targetPlatform: "linux", home: rsHome, envExtra: rsEnv, args: ["check-stale", "--json"] });
  assert(
    tsFreshStale.json?.linuxStale === false &&
      rsFreshStale.json?.linuxStale === false &&
      tsOldStale.json?.linuxStale === true &&
      rsOldStale.json?.linuxStale === true,
    "linux stale unit detection: TS == Rust parity",
    `fresh=(TS:${JSON.stringify(tsFreshStale.json)}, RS:${JSON.stringify(rsFreshStale.json)}) old=(TS:${JSON.stringify(tsOldStale.json)}, RS:${JSON.stringify(rsOldStale.json)})`,
  );

  // --skip-start must omit `systemctl --user start ppm.service`
  rmSync(tsLog, { force: true });
  rmSync(rsLog, { force: true });
  const tsSkip = runTsOp({ targetPlatform: "linux", home: tsHome, envExtra: tsEnv, op: "enable", payload: { config: cfg, skipStart: true } });
  const rsSkip = runRsOp({
    targetPlatform: "linux",
    home: rsHome,
    envExtra: rsEnv,
    args: ["enable", "--port", "8413", "--host", "127.0.0.1", "--skip-start"],
  });
  const tsSkipCalls = readCalls(tsLog);
  const rsSkipCalls = readCalls(rsLog);
  assert(
    tsSkip.exitCode === 0 &&
      rsSkip.exitCode === 0 &&
      deepEq(tsSkipCalls, rsSkipCalls) &&
      !rsSkipCalls.some((c) => c.includes(" start ")),
    "linux enable --skip-start: TS == Rust omits systemctl start",
    `TS=${JSON.stringify(tsSkipCalls)} RS=${JSON.stringify(rsSkipCalls)}`,
  );

  // Disable removes unit + autostart.json and calls stop/disable/daemon-reload
  rmSync(tsLog, { force: true });
  rmSync(rsLog, { force: true });
  const tsDis = runTsOp({ targetPlatform: "linux", home: tsHome, envExtra: tsEnv, op: "disable" });
  const rsDis = runRsOp({ targetPlatform: "linux", home: rsHome, envExtra: rsEnv, args: ["disable"] });
  assert(
    tsDis.exitCode === 0 &&
      rsDis.exitCode === 0 &&
      !existsSync(tsUnitPath) &&
      !existsSync(rsUnitPath) &&
      !existsSync(tsMetaPath) &&
      !existsSync(rsMetaPath) &&
      deepEq(readCalls(tsLog), readCalls(rsLog)),
    "linux disable: TS == Rust removes unit + metadata + matches commands",
    `TS_calls=${JSON.stringify(readCalls(tsLog))} RS_calls=${JSON.stringify(readCalls(rsLog))}`,
  );
}

// ─── 2. macOS launchd: plist parity, PATH carry, rollback on fail, status, disable ──
async function testDarwin() {
  const tsHome = join(SCRATCH, "as-ts-darwin");
  const rsHome = join(SCRATCH, "as-rs-darwin");
  const tsBin = join(SCRATCH, "bin-ts-darwin");
  const rsBin = join(SCRATCH, "bin-rs-darwin");
  const tsLog = join(SCRATCH, "calls-ts-darwin.log");
  const rsLog = join(SCRATCH, "calls-rs-darwin.log");
  mkdirSync(tsHome, { recursive: true });
  mkdirSync(rsHome, { recursive: true });
  writeFakeBinDir(tsBin, tsLog);
  writeFakeBinDir(rsBin, rsLog);

  const cfg = { port: 8413, host: "0.0.0.0", share: false, profile: "work", minimal: false };
  // Put /tools first so bunDir dedup in TS source mode produces identical order to compiled binary
  const tsEnv = { PATH: `/tools:${tsBin}:/opt/homebrew/bin:/custom/bin:/usr/bin` };
  const rsEnv = { PATH: `/tools:${rsBin}:/opt/homebrew/bin:/custom/bin:/usr/bin` };

  const tsEn = runTsOp({ targetPlatform: "darwin", home: tsHome, envExtra: tsEnv, op: "enable", payload: { config: cfg } });
  const rsEn = runRsOp({
    targetPlatform: "darwin",
    home: rsHome,
    envExtra: rsEnv,
    args: ["enable", "--port", "8413", "--host", "0.0.0.0", "--profile", "work"],
  });

  const tsPlist = join(tsHome, "Library/LaunchAgents/com.hienlh.ppm.plist");
  const rsPlist = join(rsHome, "Library/LaunchAgents/com.hienlh.ppm.plist");
  const tsMeta = join(tsHome, ".ppm/autostart.json");
  const rsMeta = join(rsHome, ".ppm/autostart.json");

  assert(
    tsEn.exitCode === 0 && existsSync(tsPlist) && existsSync(tsMeta),
    "darwin enable: TS writes plist + autostart.json",
    `exit=${tsEn.exitCode} stderr=${tsEn.stderr}`,
  );
  assert(
    rsEn.exitCode === 0 && existsSync(rsPlist) && existsSync(rsMeta),
    "darwin enable: Rust writes plist + autostart.json",
    `exit=${rsEn.exitCode} stderr=${rsEn.stderr}`,
  );

  if (existsSync(tsPlist) && existsSync(rsPlist)) {
    const tsNorm = normalizeText(readFileSync(tsPlist, "utf-8"), tsHome, ".ppm").replaceAll(tsBin, "<BIN>");
    const rsNorm = normalizeText(readFileSync(rsPlist, "utf-8"), rsHome, ".ppm").replaceAll(rsBin, "<BIN>");
    // Documented deviation (ppm/138, G19): WorkingDirectory is `<DATA_DIR>/work` (logs stay in `<DATA_DIR>`).
    const rsForParity = rsNorm.replace(
      "<key>WorkingDirectory</key>\n    <string><DATA_DIR>/work</string>",
      "<key>WorkingDirectory</key>\n    <string><DATA_DIR></string>",
    );
    assert(
      tsNorm === rsForParity &&
        rsNorm.includes("<key>WorkingDirectory</key>\n    <string><DATA_DIR>/work</string>") &&
        existsSync(join(rsHome, ".ppm/work")) &&
        rsNorm.includes("<string>com.hienlh.ppm</string>") &&
        rsNorm.includes("<key>RunAtLoad</key>\n    <true/>") &&
        rsNorm.includes("<key>KeepAlive</key>\n    <true/>") &&
        !rsNorm.includes("<key>AbandonProcessGroup</key>") &&
        !rsNorm.includes("<key>SuccessfulExit</key>") &&
        rsNorm.includes("<string><DATA_DIR>/ppm-launchd.log</string>") &&
        rsNorm.includes("<key>ThrottleInterval</key>\n    <integer>10</integer>") &&
        rsNorm.includes("/opt/homebrew/bin:/custom/bin:/usr/bin:/usr/local/bin:/bin:/usr/sbin:/sbin"),
      "darwin plist: TS == Rust normalized byte-for-byte parity (with dedicated <DATA_DIR>/work)",
      `\n--- TS ---\n${tsNorm}\n--- RS ---\n${rsNorm}`,
    );
  } else {
    fail("darwin plist: TS == Rust normalized byte-for-byte parity (with dedicated <DATA_DIR>/work)", "plist missing");
  }

  // Status parity: loaded vs unloaded (enabled stays true when plist exists even if unloaded!)
  const normStatus = (st, home) =>
    st ? { ...st, servicePath: st.servicePath ? st.servicePath.replace(home, "<HOME>") : null } : null;
  const tsSt1 = runTsOp({ targetPlatform: "darwin", home: tsHome, envExtra: { ...tsEnv, FAKE_LAUNCHCTL_LOADED: "yes" }, op: "status" });
  const rsSt1 = runRsOp({ targetPlatform: "darwin", home: rsHome, envExtra: { ...rsEnv, FAKE_LAUNCHCTL_LOADED: "yes" }, args: ["status", "--json"] });
  const tsSt2 = runTsOp({ targetPlatform: "darwin", home: tsHome, envExtra: { ...tsEnv, FAKE_LAUNCHCTL_LOADED: "no" }, op: "status" });
  const rsSt2 = runRsOp({ targetPlatform: "darwin", home: rsHome, envExtra: { ...rsEnv, FAKE_LAUNCHCTL_LOADED: "no" }, args: ["status", "--json"] });
  assert(
    tsSt1.json &&
      rsSt1.json &&
      tsSt2.json &&
      rsSt2.json &&
      deepEq(normStatus(tsSt1.json, tsHome), normStatus(rsSt1.json, rsHome)) &&
      deepEq(normStatus(tsSt2.json, tsHome), normStatus(rsSt2.json, rsHome)) &&
      rsSt2.json.enabled === true &&
      rsSt2.json.running === false &&
      rsSt2.json.details === "Plist exists but not loaded",
    "darwin status (loaded + unloaded split): TS == Rust parity",
    `st1=(TS:${JSON.stringify(tsSt1.json)},RS:${JSON.stringify(rsSt1.json)}) st2=(TS:${JSON.stringify(tsSt2.json)},RS:${JSON.stringify(rsSt2.json)})`,
  );

  // Disable cleans plist + metadata
  const tsDis = runTsOp({ targetPlatform: "darwin", home: tsHome, envExtra: tsEnv, op: "disable" });
  const rsDis = runRsOp({ targetPlatform: "darwin", home: rsHome, envExtra: rsEnv, args: ["disable"] });
  assert(
    tsDis.exitCode === 0 &&
      rsDis.exitCode === 0 &&
      !existsSync(tsPlist) &&
      !existsSync(rsPlist) &&
      !existsSync(tsMeta) &&
      !existsSync(rsMeta),
    "darwin disable: TS == Rust removes plist + metadata",
    `tsExit=${tsDis.exitCode} rsExit=${rsDis.exitCode}`,
  );

  // Rollback on launchctl bootstrap + load failure: plist MUST be written, attempted, then unlinked
  rmSync(tsLog, { force: true });
  rmSync(rsLog, { force: true });
  const tsFail = runTsOp({
    targetPlatform: "darwin",
    home: tsHome,
    envExtra: { ...tsEnv, FAKE_LAUNCHCTL_MODE: "fail-all" },
    op: "enable",
    payload: { config: cfg },
  });
  const rsFail = runRsOp({
    targetPlatform: "darwin",
    home: rsHome,
    envExtra: { ...rsEnv, FAKE_LAUNCHCTL_MODE: "fail-all" },
    args: ["enable", "--port", "8413", "--host", "0.0.0.0"],
  });
  const tsFailCalls = readCalls(tsLog);
  const rsFailCalls = readCalls(rsLog);
  assert(
    tsFail.exitCode !== 0 &&
      rsFail.exitCode !== 0 &&
      tsFailCalls.some((c) => c.startsWith("launchctl bootstrap ")) &&
      tsFailCalls.some((c) => c.startsWith("launchctl load ")) &&
      rsFailCalls.some((c) => c.startsWith("launchctl bootstrap ")) &&
      rsFailCalls.some((c) => c.startsWith("launchctl load ")) &&
      rsFail.stderr.includes("launchctl bootstrap failed") &&
      !existsSync(tsPlist) &&
      !existsSync(rsPlist) &&
      !existsSync(tsMeta) &&
      !existsSync(rsMeta),
    "darwin enable rollback on launchctl failure: TS == Rust attempts launchctl then removes plist",
    `tsExit=${tsFail.exitCode} rsExit=${rsFail.exitCode} rsCalls=${JSON.stringify(rsFailCalls)} rsErr=${JSON.stringify(rsFail.stderr)}`,
  );
}

// ─── 3. Windows Task Scheduler (Priority 5, UTF-16LE BOM, VBS, PT2M, rollback, stale) ──
async function testWindows() {
  const tsHome = join(SCRATCH, "as-ts-win32");
  const rsHome = join(SCRATCH, "as-rs-win32");
  const tsBin = join(SCRATCH, "bin-ts-win32");
  const rsBin = join(SCRATCH, "bin-rs-win32");
  const tsLog = join(SCRATCH, "calls-ts-win32.log");
  const rsLog = join(SCRATCH, "calls-rs-win32.log");
  mkdirSync(tsHome, { recursive: true });
  mkdirSync(rsHome, { recursive: true });
  writeFakeBinDir(tsBin, tsLog);
  writeFakeBinDir(rsBin, rsLog);

  const cfg = { port: 8413, host: "0.0.0.0", share: true, minimal: true };
  const winUserEnv = { USERNAME: "alice", USERDOMAIN: "MYPC" };
  const tsEnv = { PATH: `${tsBin}:/tools:/usr/bin`, ...winUserEnv };
  const rsEnv = { PATH: `${rsBin}:/tools:/usr/bin`, ...winUserEnv };

  const tsEn = runTsOp({ targetPlatform: "win32", home: tsHome, envExtra: tsEnv, op: "enable", payload: { config: cfg } });
  const rsEn = runRsOp({
    targetPlatform: "win32",
    home: rsHome,
    envExtra: rsEnv,
    args: ["enable", "--port", "8413", "--host", "0.0.0.0", "--share", "--minimal"],
  });

  // Deviation (docs/deviations.md, Windows autostart task): TS's task runs `wscript run-ppm.vbs`; Rust's runs a JScript
  // launcher, `wscript //B //Nologo //E:JScript run-ppm.js` (VBScript is absent on new Windows 11 installs), and stops
  // a run after 5 minutes. Everything else in the task matches TS byte for byte.
  const tsVbs = join(tsHome, ".ppm/run-ppm.vbs");
  const rsVbs = join(rsHome, ".ppm/run-ppm.vbs");
  const rsJs = join(rsHome, ".ppm/run-ppm.js");
  const tsXml = join(tsHome, ".ppm/ppm-task.xml");
  const rsXml = join(rsHome, ".ppm/ppm-task.xml");
  const tsMeta = join(tsHome, ".ppm/autostart.json");
  const rsMeta = join(rsHome, ".ppm/autostart.json");

  assert(
    tsEn.exitCode === 0 && existsSync(tsVbs) && existsSync(tsXml) && existsSync(tsMeta),
    "win32 enable: TS writes run-ppm.vbs + ppm-task.xml + autostart.json",
    `exit=${tsEn.exitCode} stderr=${tsEn.stderr}`,
  );
  assert(
    rsEn.exitCode === 0 && existsSync(rsJs) && !existsSync(rsVbs) && existsSync(rsXml) && existsSync(rsMeta),
    "win32 enable: Rust writes run-ppm.js (no run-ppm.vbs) + ppm-task.xml + autostart.json",
    `exit=${rsEn.exitCode} stderr=${rsEn.stderr}`,
  );

  // The launcher: TS's VBScript and Rust's JScript run the same command, hidden, not waited for.
  if (existsSync(tsVbs) && existsSync(rsJs)) {
    const readText = (p) => {
      const raw = readFileSync(p);
      return raw[0] === 0xff && raw[1] === 0xfe ? decodeUtf16LeWithBom(raw).text : raw.toString("utf-8");
    };
    const tsVbsRaw = readText(tsVbs);
    const rsJsDec = decodeUtf16LeWithBom(readFileSync(rsJs));
    const rsJsRaw = rsJsDec.text;
    assert(
      tsVbsRaw.includes('objShell.Run """/tools/bun"" run /oracle/src/index.ts __ensure_supervisor__", 0, False') &&
        rsJsDec.hasBom &&
        rsJsRaw ===
          'try {\n  new ActiveXObject("WScript.Shell").Run("\\"/tools/ppm-server\\" __ensure_supervisor__", 0, false);\n} catch (e) {}\n' &&
        !rsJsRaw.includes("__supervise__"),
      "win32 launcher: TS VBScript and Rust JScript (UTF-16 BOM) run the watchdog check hidden, not waited for",
      `\n--- TS ---\n${tsVbsRaw}\n--- RS ---\n${rsJsRaw}`,
    );
  } else {
    fail("win32 launcher: TS VBScript and Rust JScript (UTF-16 BOM) run the watchdog check hidden, not waited for", "launcher file missing");
  }

  // Task Scheduler XML: UTF-16LE with BOM 0xFF 0xFE + Priority 5 + PT2M + UserId; the action and run limit differ
  if (existsSync(tsXml) && existsSync(rsXml)) {
    const tsDec = decodeUtf16LeWithBom(readFileSync(tsXml));
    const rsDec = decodeUtf16LeWithBom(readFileSync(rsXml));
    const tsNorm = normalizeText(tsDec.text, tsHome, ".ppm");
    const rsNorm = normalizeText(rsDec.text, rsHome, ".ppm");
    const rsLimit = "<ExecutionTimeLimit>PT5M</ExecutionTimeLimit>";
    const tsArgs = '<Arguments>"<DATA_DIR>/run-ppm.vbs"</Arguments>';
    const rsArgs = '<Arguments>//B //Nologo //E:JScript "<DATA_DIR>/run-ppm.js"</Arguments>';
    // Documented deviation (ppm/138, G19): Rust sets `<WorkingDirectory><DATA_DIR>/work</WorkingDirectory>` in `<Exec>`.
    const rsNoWork = rsNorm.replace("      <WorkingDirectory><DATA_DIR>/work</WorkingDirectory>\n", "");
    assert(
      tsDec.hasBom &&
        rsDec.hasBom &&
        tsNorm.includes("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>") &&
        tsNorm.includes(tsArgs) &&
        tsNorm.replace("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>", rsLimit).replace(tsArgs, rsArgs) === rsNoWork &&
        rsNorm.includes("<WorkingDirectory><DATA_DIR>/work</WorkingDirectory>") &&
        existsSync(join(rsHome, ".ppm/work")) &&
        rsNorm.includes(rsLimit) &&
        rsNorm.startsWith('<?xml version="1.0" encoding="UTF-16"?>') &&
        rsNorm.includes("<Priority>5</Priority>") &&
        rsNorm.includes("<Interval>PT2M</Interval>") &&
        rsNorm.includes("<UserId>MYPC\\alice</UserId>") &&
        rsNorm.includes("<LogonType>InteractiveToken</LogonType>") &&
        rsNorm.includes("<RunLevel>LeastPrivilege</RunLevel>") &&
        rsNorm.includes("<Command>wscript.exe</Command>") &&
        rsNorm.includes(rsArgs),
      "win32 Task Scheduler XML (UTF-16LE BOM + Priority 5 + PT2M): TS == Rust byte-for-byte parity but the action, run limit and <DATA_DIR>/work",
      `tsBom=${tsDec.hasBom} rsBom=${rsDec.hasBom}\n--- TS ---\n${tsNorm}\n--- RS ---\n${rsNorm}`,
    );
  } else {
    fail("win32 Task Scheduler XML (UTF-16LE BOM + Priority 5 + PT2M): TS == Rust byte-for-byte parity but the action, run limit and <DATA_DIR>/work", "XML missing");
  }

  // schtasks /Create + legacy reg delete sequence + taskVersion (TS 2, Rust 3)
  const normCalls = (calls, home, subdir) =>
    calls.map((c) => c.replaceAll(`${home}/${subdir}`, "<DATA_DIR>"));
  const tsCalls = normCalls(readCalls(tsLog), tsHome, ".ppm");
  const rsCalls = normCalls(readCalls(rsLog), rsHome, ".ppm");
  const tsMetaObj = existsSync(tsMeta) ? JSON.parse(readFileSync(tsMeta, "utf-8")) : null;
  const rsMetaObj = existsSync(rsMeta) ? JSON.parse(readFileSync(rsMeta, "utf-8")) : null;
  assert(
    deepEq(tsCalls, rsCalls) &&
      rsCalls.includes("schtasks /Create /TN PPM /XML <DATA_DIR>/ppm-task.xml /F") &&
      rsCalls.includes("reg delete HKCU\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run /v PPM /f") &&
      tsMetaObj?.taskVersion === 2 &&
      // Rust's task differs (JScript launcher, PT5M), so it is version 3 and an older one is re-registered.
      rsMetaObj?.taskVersion === 3,
    "win32 enable commands: TS == Rust parity (taskVersion TS 2, Rust 3)",
    `TS=${JSON.stringify(tsCalls)} RS=${JSON.stringify(rsCalls)} rsMeta=${JSON.stringify(rsMetaObj)}`,
  );

  // Status parity: task exists vs missing
  // The service path names each side's launcher (TS run-ppm.vbs, Rust run-ppm.js); compared without its extension.
  const normWinStatus = (st, home, subdir) =>
    st
      ? {
          ...st,
          servicePath: st.servicePath
            ? st.servicePath.replace(`${home}/${subdir}`, "<DATA_DIR>").replace(/run-ppm\.(vbs|js)$/, "run-ppm.<launcher>")
            : null,
        }
      : null;
  const tsSt1 = runTsOp({ targetPlatform: "win32", home: tsHome, envExtra: { ...tsEnv, FAKE_SCHTASKS_EXISTS: "yes" }, op: "status" });
  const rsSt1 = runRsOp({ targetPlatform: "win32", home: rsHome, envExtra: { ...rsEnv, FAKE_SCHTASKS_EXISTS: "yes" }, args: ["status", "--json"] });
  const tsSt2 = runTsOp({ targetPlatform: "win32", home: tsHome, envExtra: { ...tsEnv, FAKE_SCHTASKS_EXISTS: "no" }, op: "status" });
  const rsSt2 = runRsOp({ targetPlatform: "win32", home: rsHome, envExtra: { ...rsEnv, FAKE_SCHTASKS_EXISTS: "no" }, args: ["status", "--json"] });
  assert(
    tsSt1.json &&
      rsSt1.json &&
      tsSt2.json &&
      rsSt2.json &&
      deepEq(normWinStatus(tsSt1.json, tsHome, ".ppm"), normWinStatus(rsSt1.json, rsHome, ".ppm")) &&
      deepEq(normWinStatus(tsSt2.json, tsHome, ".ppm"), normWinStatus(rsSt2.json, rsHome, ".ppm")) &&
      rsSt1.json.enabled === true &&
      rsSt1.json.servicePath?.endsWith("/run-ppm.js") &&
      rsSt1.json.running === false &&
      rsSt1.json.platform === "windows (Task Scheduler)" &&
      rsSt1.json.details === "Registered (will run at next logon)" &&
      rsSt2.json.enabled === false &&
      rsSt2.json.details === "Not configured",
    "win32 status (registered + absent): TS == Rust parity",
    `st1=(TS:${JSON.stringify(tsSt1.json)},RS:${JSON.stringify(rsSt1.json)}) st2=(TS:${JSON.stringify(tsSt2.json)},RS:${JSON.stringify(rsSt2.json)})`,
  );

  // Stale Windows task version check: each side's own taskVersion (TS 2, Rust 3) => null; missing => config
  const tsStaleCur = runTsOp({ targetPlatform: "win32", home: tsHome, envExtra: tsEnv, op: "stale" });
  const rsStaleCur = runRsOp({ targetPlatform: "win32", home: rsHome, envExtra: rsEnv, args: ["check-stale", "--json"] });
  if (tsMetaObj) {
    const oldMeta = { ...tsMetaObj };
    delete oldMeta.taskVersion;
    writeFileSync(tsMeta, JSON.stringify(oldMeta, null, 2));
  }
  if (rsMetaObj) {
    const oldMeta = { ...rsMetaObj };
    delete oldMeta.taskVersion;
    writeFileSync(rsMeta, JSON.stringify(oldMeta, null, 2));
  }
  const tsStaleOld = runTsOp({ targetPlatform: "win32", home: tsHome, envExtra: tsEnv, op: "stale" });
  const rsStaleOld = runRsOp({ targetPlatform: "win32", home: rsHome, envExtra: rsEnv, args: ["check-stale", "--json"] });
  assert(
    tsStaleCur.json?.staleWindowsConfig === null &&
      rsStaleCur.json?.staleWindowsConfig === null &&
      tsStaleOld.json?.staleWindowsConfig?.port === 8413 &&
      rsStaleOld.json?.staleWindowsConfig?.port === 8413 &&
      rsStaleOld.json?.staleWindowsConfig?.share === true &&
      rsStaleOld.json?.staleWindowsConfig?.minimal === true,
    "win32 stale taskVersion detection: TS == Rust parity",
    `cur=(TS:${JSON.stringify(tsStaleCur.json)},RS:${JSON.stringify(rsStaleCur.json)}) old=(TS:${JSON.stringify(tsStaleOld.json)},RS:${JSON.stringify(rsStaleOld.json)})`,
  );

  // Disable deletes task + legacy Run key + removes VBS, XML, autostart.json
  rmSync(tsLog, { force: true });
  rmSync(rsLog, { force: true });
  const tsDis = runTsOp({ targetPlatform: "win32", home: tsHome, envExtra: tsEnv, op: "disable" });
  const rsDis = runRsOp({ targetPlatform: "win32", home: rsHome, envExtra: rsEnv, args: ["disable"] });
  assert(
    tsDis.exitCode === 0 &&
      rsDis.exitCode === 0 &&
      !existsSync(tsVbs) &&
      !existsSync(rsVbs) &&
      !existsSync(rsJs) &&
      !existsSync(tsXml) &&
      !existsSync(rsXml) &&
      !existsSync(tsMeta) &&
      !existsSync(rsMeta) &&
      deepEq(readCalls(tsLog), readCalls(rsLog)),
    "win32 disable: TS == Rust removes the launcher (TS VBS, Rust JS)/XML/metadata + matches commands",
    `TS=${JSON.stringify(readCalls(tsLog))} RS=${JSON.stringify(readCalls(rsLog))}`,
  );

  // Rollback on schtasks /Create failure: leaves neither VBS nor XML nor metadata
  rmSync(tsLog, { force: true });
  rmSync(rsLog, { force: true });
  const tsFail = runTsOp({
    targetPlatform: "win32",
    home: tsHome,
    envExtra: { ...tsEnv, FAKE_SCHTASKS_MODE: "fail-create" },
    op: "enable",
    payload: { config: cfg },
  });
  const rsFail = runRsOp({
    targetPlatform: "win32",
    home: rsHome,
    envExtra: { ...rsEnv, FAKE_SCHTASKS_MODE: "fail-create" },
    args: ["enable", "--port", "8413", "--host", "0.0.0.0"],
  });
  const tsFailCalls = readCalls(tsLog);
  const rsFailCalls = readCalls(rsLog);
  assert(
    tsFail.exitCode !== 0 &&
      rsFail.exitCode !== 0 &&
      tsFailCalls.some((c) => c.startsWith("schtasks /Create ")) &&
      rsFailCalls.some((c) => c.startsWith("schtasks /Create ")) &&
      rsFail.stderr.includes("schtasks create failed") &&
      !existsSync(tsVbs) &&
      !existsSync(rsVbs) &&
      !existsSync(rsJs) &&
      !existsSync(tsXml) &&
      !existsSync(rsXml) &&
      !existsSync(tsMeta) &&
      !existsSync(rsMeta),
    "win32 enable rollback on schtasks failure: TS == Rust attempts schtasks then removes the launcher + XML",
    `tsExit=${tsFail.exitCode} rsExit=${rsFail.exitCode} rsCalls=${JSON.stringify(rsFailCalls)} rsErr=${JSON.stringify(rsFail.stderr)}`,
  );
}

// ─── 4. Isolation guard: isolated PPM_HOME / PPM_RS_HOME refuses enable & disable ──
async function testIsolationGuard() {
  const tsHome = join(SCRATCH, "as-ts-iso");
  const rsHome = join(SCRATCH, "as-rs-iso");
  const tsBin = join(SCRATCH, "bin-ts-iso");
  const rsBin = join(SCRATCH, "bin-rs-iso");
  const tsLog = join(SCRATCH, "calls-ts-iso.log");
  const rsLog = join(SCRATCH, "calls-rs-iso.log");
  mkdirSync(tsHome, { recursive: true });
  mkdirSync(rsHome, { recursive: true });
  writeFakeBinDir(tsBin, tsLog);
  writeFakeBinDir(rsBin, rsLog);

  const tsIsoDir = join(SCRATCH, "iso-ts-data");
  const rsIsoDir = join(SCRATCH, "iso-rs-data");
  mkdirSync(tsIsoDir, { recursive: true });
  mkdirSync(rsIsoDir, { recursive: true });

  const tsEnv = { PATH: `${tsBin}:/tools:/usr/bin`, PPM_HOME: tsIsoDir };
  const rsEnv = { PATH: `${rsBin}:/tools:/usr/bin`, PPM_RS_HOME: rsIsoDir };
  const cfg = { port: 8413, host: "127.0.0.1", share: false };

  const tsEn = runTsOp({ targetPlatform: "linux", home: tsHome, envExtra: tsEnv, op: "enable", payload: { config: cfg } });
  const rsEn = runRsOp({ targetPlatform: "linux", home: rsHome, envExtra: rsEnv, args: ["enable", "--port", "8413", "--host", "127.0.0.1"] });
  const tsDis = runTsOp({ targetPlatform: "linux", home: tsHome, envExtra: tsEnv, op: "disable" });
  const rsDis = runRsOp({ targetPlatform: "linux", home: rsHome, envExtra: rsEnv, args: ["disable"] });

  const tsUnit = join(tsHome, ".config/systemd/user/ppm.service");
  const rsUnit = join(rsHome, ".config/systemd/user/ppm.service");

  assert(
    tsEn.exitCode === 0 &&
      tsDis.exitCode === 0 &&
      String(tsEn.json?.result || "").includes("PPM_HOME") &&
      String(tsDis.json?.result || "").includes("PPM_HOME") &&
      !existsSync(tsUnit) &&
      readCalls(tsLog).length === 0,
    "isolation guard: TS refuses enable/disable with zero files or service calls",
    `en=${JSON.stringify(tsEn.json)} dis=${JSON.stringify(tsDis.json)} calls=${JSON.stringify(readCalls(tsLog))}`,
  );

  assert(
    rsEn.exitCode === 0 &&
      rsDis.exitCode === 0 &&
      (rsEn.stdout + rsEn.stderr).includes("isolated") &&
      (rsDis.stdout + rsDis.stderr).includes("isolated") &&
      !existsSync(rsUnit) &&
      readCalls(rsLog).length === 0,
    "isolation guard: Rust refuses enable/disable with zero files or service calls",
    `enExit=${rsEn.exitCode} out=${JSON.stringify(rsEn.stdout)} err=${JSON.stringify(rsEn.stderr)} disOut=${JSON.stringify(rsDis.stdout)} calls=${JSON.stringify(readCalls(rsLog))}`,
  );
}

// ─── 5. enable with no --port registers the configured port, as TS (`configService.get("port")`) ──
// TS reads it in its CLI (`src/cli/commands/autostart.ts`), outside the register module paired above, so this case is
// Rust's CLI against TS's rule: the configured port and host, never a fixed 8080 (ppm/95 C2).
async function testEnablePortFromConfig() {
  const rsHome = join(SCRATCH, "as-rs-config-port");
  const rsBin = join(SCRATCH, "bin-rs-config-port");
  const rsLog = join(SCRATCH, "calls-rs-config-port.log");
  mkdirSync(rsHome, { recursive: true });
  writeFakeBinDir(rsBin, rsLog);
  const env = { HOME: rsHome, USER: "tester", PATH: `${rsBin}:/tools:/usr/bin`, PPM_RS_PORT: "0" };
  const unitPath = join(rsHome, ".config/systemd/user/ppm.service");

  const fresh = runRsOp({ targetPlatform: "linux", home: rsHome, envExtra: { PATH: env.PATH }, args: ["enable", "--skip-start"] });
  const freshUnit = existsSync(unitPath) ? readFileSync(unitPath, "utf8") : "";
  assert(
    fresh.exitCode === 0 && freshUnit.includes(" __supervise__ 8080 0.0.0.0"),
    "enable on a machine with no config registers TS's defaults, 8080 on 0.0.0.0",
    `exit=${fresh.exitCode} stderr=${fresh.stderr} unit=${freshUnit}`,
  );

  const setPort = runCmd([RS_BIN, "config", "set", "port", "8531"], env);
  const setHost = runCmd([RS_BIN, "config", "set", "host", "127.0.0.1"], env);
  const en = runRsOp({ targetPlatform: "linux", home: rsHome, envExtra: { PATH: env.PATH }, args: ["enable", "--skip-start"] });
  const unit = existsSync(unitPath) ? readFileSync(unitPath, "utf8") : "";
  assert(
    setPort.exitCode === 0 && setHost.exitCode === 0 && en.exitCode === 0 &&
      unit.includes(" __supervise__ 8531 127.0.0.1") && !unit.includes("8080"),
    "enable with no --port registers the configured port and host",
    `set=${setPort.exitCode}/${setHost.exitCode} ${setPort.stderr}${setHost.stderr} exit=${en.exitCode} stderr=${en.stderr} unit=${unit}`,
  );

  const flag = runRsOp({ targetPlatform: "linux", home: rsHome, envExtra: { PATH: env.PATH }, args: ["enable", "--skip-start", "--port", "8533"] });
  const flagUnit = existsSync(unitPath) ? readFileSync(unitPath, "utf8") : "";
  assert(
    flag.exitCode === 0 && flagUnit.includes(" __supervise__ 8533 127.0.0.1"),
    "enable --port overrides the configured port and keeps the configured host",
    `exit=${flag.exitCode} stderr=${flag.stderr} unit=${flagUnit}`,
  );
}

// ─── 6. What the CLI prints (ppm/95 T10a, C3): TS 0.27's own `ppm autostart …` against this build's, byte for byte ──
// The cases above call TS's service functions; this one runs both CLIs as a user does, on this (Linux) host with the
// fake systemctl/loginctl, and compares stdout, stderr and the exit code once the scratch homes are named alike.
async function testCliText() {
  const tsHome = join(SCRATCH, "cli-ts");
  const rsHome = join(SCRATCH, "cli-rs");
  const tsBin = join(SCRATCH, "bin-cli-ts");
  const rsBin = join(SCRATCH, "bin-cli-rs");
  mkdirSync(tsHome, { recursive: true });
  mkdirSync(rsHome, { recursive: true });
  writeFakeBinDir(tsBin, join(SCRATCH, "calls-cli-ts.log"));
  writeFakeBinDir(rsBin, join(SCRATCH, "calls-cli-rs.log"));
  const run = (which, args, extra = {}) => {
    const home = which === "ts" ? tsHome : rsHome;
    const env = {
      HOME: home,
      USER: "tester",
      PATH: `${which === "ts" ? tsBin : rsBin}:/tools:/usr/bin`,
      PPM_RS_PORT: "0",
      ...extra,
    };
    const cmd = which === "ts" ? [BUN, "/oracle/src/index.ts", "autostart", ...args] : [RS_BIN, "autostart", ...args];
    const r = runCmd(cmd, env);
    // TS's logger writes its own lines to stderr (`[config] Loaded from SQLite`); they are log output, not the
    // command's text, and this build logs to ppm.log instead.
    const stderr = r.stderr.replace(/^\[[a-z-]+\] .*\n/gm, "");
    return { code: r.exitCode, stdout: normalizeText(r.stdout, home, ".ppm"), stderr: normalizeText(stderr, home, ".ppm") };
  };
  const same = (label, args, extra = {}, streams = ["stdout"]) => {
    const ts = run("ts", args, extra);
    const rs = run("rs", args, extra);
    const fields = ["code", ...streams];
    assert(
      fields.every((f) => ts[f] === rs[f]),
      `cli text: ${label}: TS == Rust (${fields.join(", ")})`,
      `TS=${JSON.stringify(ts)} RS=${JSON.stringify(rs)}`,
    );
    return ts;
  };

  const en = same("enable -p 8413 -s", ["enable", "-p", "8413", "-s"]);
  assert(en.code === 0 && en.stdout.includes("  ✓  Auto-start enabled\n"), "cli text: enable succeeded", JSON.stringify(en));
  same("status", ["status"]);
  same("disable", ["disable"]);
  same("status after disable", ["status"]);
  const failed = same("enable when systemctl enable fails", ["enable", "-p", "8413"], { FAKE_SYSTEMCTL_MODE: "fail-enable" }, ["stdout", "stderr"]);
  assert(failed.code === 1 && failed.stderr.startsWith("  ✗  Failed to enable auto-start: "), "cli text: a failed enable says so", JSON.stringify(failed));
}

await testLinux();
await testDarwin();
await testWindows();
await testIsolationGuard();
await testEnablePortFromConfig();
await testCliText();

console.log(`p15-autostart: ${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
