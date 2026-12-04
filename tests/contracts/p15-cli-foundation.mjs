// Paired TS (b22b8718) == Rust contract for p15-cli Slice (a) foundation:
//   1. Root CLI (--version, --help, --profile validation & conflict, stopped status --json)
//   2. Offline direct config get|set, secret redaction, AI-chat/cross-DB guards, occupied config.port fail-closed
//   3. Unsupervised server endpoint file (0600, stale pruning, clean SIGTERM removal),
//      /api/cli/hello (valid proof, bad nonce, browser/proxy 403, ACAO: null),
//      authenticated CLI config set, bogus-proof refusal, multi-server ambiguity + --instance
//   4. Supervised (__serve__ 0 127.0.0.1) dedicated helloPort split (main port 403, helloPort 200 over mainPort)
//   5. Named profile (--profile dev) isolation offline + live server
import { Database } from "bun:sqlite";
import { createHmac } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { join } from "node:path";

// The current version is whatever the Rust binary reports: the runner writes it into the reference's
// package.json (reference-version.sh), so both sides report it. Other versions are placed relative to it.
const VERSION = JSON.parse(readFileSync("/oracle/package.json", "utf8")).version;

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8485),
  rs: Number(process.env.PPM_RS_PORT || 8483),
};
const DEV_PORTS = {
  ts: PORTS.ts + 4,
  rs: PORTS.rs + 4,
};
const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};
const SIDES = ["ts", "rs"];
const ANSI_RE = /\x1b\[[0-9;]*m/g;

let passed = 0;
let failed = 0;
function check(label, ok, detail) {
  if (ok) {
    passed++;
    console.log(`PASS ${label}`);
  } else {
    failed++;
    console.error(`FAIL ${label}`, detail === undefined ? "" : JSON.stringify(detail));
  }
}

function stripAnsi(s) {
  return String(s ?? "").replace(ANSI_RE, "");
}

function dbFileFor(side, profile = null) {
  if (profile) return `ppm.${profile}.db`;
  return side === "ts" ? "ppm.db" : "ppm-rs.db";
}

function endpointFilePath(side, pid, profile = null) {
  return join(HOMES[side], `server-endpoint.${dbFileFor(side, profile)}.${pid}.json`);
}

function hmacProof(token, nonce, instanceId, port) {
  return createHmac("sha256", token).update(`${nonce}|${instanceId}|${port}`).digest("hex");
}

function baseEnv(side, extra = {}) {
  const env = {
    PATH: process.env.PATH || "/tools:/usr/bin",
    HOME: process.env.HOME || "/scratch/home",
    SHELL: "/bin/bash",
    PPM_HOME: HOMES.ts,
    PPM_RS_HOME: HOMES.rs,
    ...extra,
  };
  return env;
}

async function runCli(side, args, extraEnv = {}) {
  const cmd = side === "ts" ? ["/tools/bun", "/oracle/src/index.ts", ...args] : ["/tools/ppm-server", ...args];
  const proc = Bun.spawn(cmd, {
    env: baseEnv(side, extraEnv),
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return {
    exitCode,
    rawStdout: stdout,
    stdout: stripAnsi(stdout),
    stderr: stripAnsi(stderr),
  };
}

function spawnServer(side, port, profile = null) {
  const args = ["__serve__", String(port), "127.0.0.1"];
  if (profile) args.push(profile);
  const cmd = side === "ts" ? ["/tools/bun", "/oracle/src/index.ts", ...args] : ["/tools/ppm-server", ...args];
  return Bun.spawn(cmd, {
    env: baseEnv(side),
    stdout: "ignore",
    stderr: "pipe",
  });
}

async function stopProc(proc) {
  if (!proc) return;
  try {
    proc.kill("SIGTERM");
  } catch {}
  const timer = setTimeout(() => {
    try {
      proc.kill("SIGKILL");
    } catch {}
  }, 5000);
  try {
    await proc.exited;
  } finally {
    clearTimeout(timer);
  }
}

async function waitFor(fn, timeoutMs = 15_000, stepMs = 100) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const v = await fn();
      if (v) return v;
    } catch {}
    await Bun.sleep(stepMs);
  }
  return null;
}

function readAuthToken(side, profile = null) {
  const dbPath = join(HOMES[side], dbFileFor(side, profile));
  const db = new Database(dbPath, { readonly: true });
  try {
    if (side === "ts") {
      const row = db.query("SELECT value FROM config WHERE key = 'auth'").get();
      return row ? JSON.parse(row.value).token || "" : "";
    }
    const row = db.query("SELECT token FROM auth").get();
    return row ? row.token || "" : "";
  } finally {
    db.close();
  }
}

function listenDummyTcp(port = 0) {
  return new Promise((resolve, reject) => {
    const srv = createServer((sock) => sock.end());
    srv.once("error", reject);
    srv.listen(port, "127.0.0.1", () => {
      const addr = srv.address();
      resolve({
        port: addr.port,
        close: () => new Promise((r) => srv.close(() => r())),
      });
    });
  });
}

function startFakeHelloServer(badInstanceId = "fake-inst") {
  const srv = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(req) {
      const u = new URL(req.url);
      if (u.pathname === "/api/cli/hello") {
        return Response.json({
          ok: true,
          data: {
            instanceId: badInstanceId,
            dbFile: "ppm.db",
            version: VERSION,
            proof: "0".repeat(64),
          },
        });
      }
      return new Response("not found", { status: 404 });
    },
  });
  return {
    port: srv.port,
    stop: () => srv.stop(true),
  };
}

async function rawHttp(port, path, headers = {}) {
  const res = await fetch(`http://127.0.0.1:${port}${path}`, {
    headers,
    redirect: "manual",
  });
  const text = await res.text();
  let json = null;
  try {
    json = JSON.parse(text);
  } catch {}
  return {
    status: res.status,
    acao: res.headers.get("access-control-allow-origin"),
    text,
    json,
  };
}

// =========================================================================
// 1. Root CLI (--version, --help, invalid/conflicting --profile, status --json)
// =========================================================================
{
  const ver = {};
  const help = {};
  const badProf = {};
  const missingValProf = {};
  const lastWinsProf = {};
  const stJson = {};
  for (const side of SIDES) {
    ver[side] = await runCli(side, ["--version"]);
    check(`${side}: --version exits 0 and prints ${VERSION}`, ver[side].exitCode === 0 && ver[side].stdout.trim() === VERSION, ver[side]);
    check(`${side}: --version does not create DB file`, !existsSync(join(HOMES[side], dbFileFor(side))));

    help[side] = await runCli(side, ["--help"]);
    check(
      `${side}: --help exits 0 and lists status + config`,
      help[side].exitCode === 0 && help[side].stdout.includes("status") && help[side].stdout.includes("config"),
      { exitCode: help[side].exitCode },
    );

    badProf[side] = await runCli(side, ["--profile", "../evil", "status"]);
    check(`${side}: invalid --profile rejected`, badProf[side].exitCode !== 0 && badProf[side].stderr.length > 0, badProf[side]);

    missingValProf[side] = await runCli(side, ["--profile", "--json", "status"]);
    check(
      `${side}: --profile without value rejected`,
      missingValProf[side].exitCode !== 0 && missingValProf[side].stderr.includes("--profile needs a value"),
      missingValProf[side],
    );

    lastWinsProf[side] = await runCli(side, ["--profile", "alpha", "--profile", "default", "status", "--json"]);
    check(`${side}: repeated --profile uses last value cleanly`, lastWinsProf[side].exitCode === 0, lastWinsProf[side]);

    stJson[side] = await runCli(side, ["status", "--json"]);
    let parsed = null;
    try {
      parsed = JSON.parse(stJson[side].stdout.trim());
    } catch {}
    check(
      `${side}: stopped status --json is clean JSON with running=false, healthy=false`,
      stJson[side].exitCode === 0 && parsed !== null && parsed.running === false && parsed.healthy === false,
      { exitCode: stJson[side].exitCode, stdout: stJson[side].stdout, stderr: stJson[side].stderr },
    );

    const stAllJson = await runCli(side, ["status", "--all", "--json"]);
    let allParsed = null;
    try {
      allParsed = JSON.parse(stAllJson.stdout.trim());
    } catch {}
    check(
      `${side}: stopped status --all --json returns {tracked,ppm,cloudflared}`,
      stAllJson.exitCode === 0 &&
        allParsed !== null &&
        typeof allParsed.tracked === "object" &&
        allParsed.tracked !== null &&
        allParsed.tracked.running === false &&
        !("healthy" in allParsed.tracked) &&
        Array.isArray(allParsed.ppm) &&
        Array.isArray(allParsed.cloudflared),
      { exitCode: stAllJson.exitCode, stdout: stAllJson.stdout.slice(0, 300), stderr: stAllJson.stderr },
    );

    const stAllHuman = await runCli(side, ["status", "--all"]);
    check(
      `${side}: stopped status --all prints process listing`,
      stAllHuman.exitCode === 0 &&
        stAllHuman.stdout.includes("PPM system processes") &&
        stAllHuman.stdout.includes("Tracked daemon:"),
      { exitCode: stAllHuman.exitCode, stdout: stAllHuman.stdout.slice(0, 300) },
    );
  }
  check("paired: --version stdout identical", ver.ts.stdout.trim() === ver.rs.stdout.trim());
  check("paired: invalid --profile exit parity", (badProf.ts.exitCode !== 0) === (badProf.rs.exitCode !== 0));
  check("paired: missing --profile value exit parity", (missingValProf.ts.exitCode !== 0) === (missingValProf.rs.exitCode !== 0));
  check("paired: repeated --profile last-wins exit parity", lastWinsProf.ts.exitCode === lastWinsProf.rs.exitCode);
}

// =========================================================================
// 2. Offline direct config get|set, redaction, AI-chat guards, occupied-port fail-closed
// =========================================================================
for (const side of SIDES) {
  mkdirSync(HOMES[side], { recursive: true });
  const dbFile = dbFileFor(side);

  const setOff = await runCli(side, ["config", "set", "device_name", "offline-box"]);
  check(
    `${side}: offline config set writes directly with stderr notice`,
    setOff.exitCode === 0 &&
      setOff.stderr.includes(`No PPM is running on ${dbFile}; written directly`) &&
      setOff.stdout.includes("Updated: device_name = offline-box"),
    setOff,
  );

  const getOff = await runCli(side, ["config", "get", "device_name"]);
  check(
    `${side}: config get reads offline value`,
    getOff.exitCode === 0 && getOff.stdout.includes("device_name = offline-box"),
    getOff,
  );

  const token = readAuthToken(side);
  check(`${side}: DB auth token is non-empty`, token.length >= 16);

  const getSecret = await runCli(side, ["config", "get", "auth.token"]);
  check(
    `${side}: config get auth.token redacts and never leaks token`,
    getSecret.exitCode === 0 &&
      getSecret.stdout.includes("(secret — use the API's masked status endpoint)") &&
      !getSecret.stdout.includes(token) &&
      !getSecret.stderr.includes(token),
    { exitCode: getSecret.exitCode, hasHint: getSecret.stdout.includes("(secret") },
  );

  const getAuthObj = await runCli(side, ["config", "get", "auth"]);
  const jsonStart = getAuthObj.stdout.indexOf("{");
  let authParsed = null;
  if (jsonStart >= 0) {
    try {
      authParsed = JSON.parse(getAuthObj.stdout.slice(jsonStart));
    } catch {}
  }
  check(
    `${side}: config get auth deep-redacts token to [REDACTED] and never leaks token`,
    getAuthObj.exitCode === 0 &&
      authParsed?.token === "[REDACTED]" &&
      !getAuthObj.stdout.includes(token) &&
      !getAuthObj.stderr.includes(token),
    { exitCode: getAuthObj.exitCode, authParsed },
  );

  const setSecret = await runCli(side, ["config", "set", "auth.token", "leaked-value"]);
  check(
    `${side}: config set auth.token refused before write`,
    setSecret.exitCode !== 0 && setSecret.stderr.toLowerCase().includes("secret"),
    setSecret,
  );

  const aiExposure = await runCli(side, ["config", "set", "port", "8499"], { PPM_AI_CHAT: "1" });
  check(
    `${side}: PPM_AI_CHAT=1 refuses exposure key port`,
    aiExposure.exitCode !== 0 && aiExposure.stderr.includes("not changed from an AI chat"),
    aiExposure,
  );

  const aiCrossDb = await runCli(side, ["config", "set", "device_name", "hijack"], {
    PPM_AI_CHAT: "1",
    PPM_ASSISTANT_DB: "/scratch/other/ppm.other.db",
  });
  check(
    `${side}: PPM_AI_CHAT=1 + mismatched PPM_ASSISTANT_DB refuses write`,
    aiCrossDb.exitCode !== 0 && aiCrossDb.stderr.includes("belongs to the PPM on ppm.other.db"),
    aiCrossDb,
  );

  // Occupied config.port with NO endpoint file must refuse (never direct-write).
  const freeProbe = await listenDummyTcp(0);
  const occupiedPort = freeProbe.port;
  await freeProbe.close();

  const setPortOk = await runCli(side, ["config", "set", "port", String(occupiedPort)]);
  check(`${side}: offline config set port to free port ${occupiedPort}`, setPortOk.exitCode === 0, setPortOk);

  const holder = await listenDummyTcp(occupiedPort);
  try {
    const blocked = await runCli(side, ["config", "set", "device_name", "must-not-write"]);
    check(
      `${side}: occupied config.port with no endpoint file fails closed`,
      blocked.exitCode !== 0 && blocked.stderr.includes(`Something is listening on port ${occupiedPort}`),
      blocked,
    );
    const unchanged = await runCli(side, ["config", "get", "device_name"]);
    check(
      `${side}: occupied config.port refusal left DB untouched`,
      unchanged.exitCode === 0 && unchanged.stdout.includes("device_name = offline-box"),
      unchanged,
    );
  } finally {
    await holder.close();
  }

  // Restore port to this side's assigned scratch port.
  const restorePort = await runCli(side, ["config", "set", "port", String(PORTS[side])]);
  check(`${side}: restore offline config port=${PORTS[side]}`, restorePort.exitCode === 0, restorePort);

  // Corrupt DB must propagate a real read failure (never silently return defaults or overwrite).
  const corruptPath = join(HOMES[side], "ppm.corrupt.db");
  writeFileSync(corruptPath, "not-a-sqlite-database");
  const corruptGet = await runCli(side, ["--profile", "corrupt", "config", "get", "port"]);
  check(`${side}: corrupt DB config get propagates read error`, corruptGet.exitCode !== 0, corruptGet);
  const corruptSet = await runCli(side, ["--profile", "corrupt", "config", "set", "device_name", "nope"]);
  check(
    `${side}: corrupt DB config set propagates read error and leaves file intact`,
    corruptSet.exitCode !== 0 && readFileSync(corruptPath, "utf8") === "not-a-sqlite-database",
    corruptSet,
  );
  rmSync(corruptPath, { force: true });
}

// Rust non-initializing read-only guarantee: older DB with refused --instance AND config get
// must keep schema, user_version, journal_mode, and absence of auth/WAL completely unchanged.
{
  const oldPath = join(HOMES.rs, "ppm.oldtest.db");
  {
    const seed = new Database(oldPath);
    seed.exec("CREATE TABLE legacy(v TEXT); INSERT INTO legacy VALUES('keep'); PRAGMA user_version = 0;");
    seed.close();
  }
  const verifyOldUntouched = (label) => {
    const db = new Database(oldPath, { readonly: true });
    try {
      const uv = db.query("PRAGMA user_version").get().user_version;
      const jm = db.query("PRAGMA journal_mode").get().journal_mode;
      const tables = db
        .query("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
        .all()
        .map((r) => r.name);
      const val = db.query("SELECT v FROM legacy").get()?.v;
      const hasWal = existsSync(`${oldPath}-wal`);
      check(
        label,
        uv === 0 && jm.toLowerCase() === "delete" && tables.length === 1 && tables[0] === "legacy" && val === "keep" && !hasWal,
        { uv, jm, tables, val, hasWal },
      );
    } finally {
      db.close();
    }
  };

  const refusedOld = await runCli("rs", ["--profile", "oldtest", "--instance", "999999", "config", "set", "device_name", "nope"]);
  check(
    "rs: refused --instance against older DB exits non-zero with refusal",
    refusedOld.exitCode !== 0 && refusedOld.stderr.includes("is instance 999999"),
    refusedOld,
  );
  verifyOldUntouched("rs: refused --instance left older DB schema/user_version/auth/WAL unchanged");

  const getOld = await runCli("rs", ["--profile", "oldtest", "config", "get", "port"]);
  check(
    "rs: config get on older DB returns default without mutating DB",
    getOld.exitCode === 0 && getOld.stdout.includes("port = 8080"),
    getOld,
  );
  verifyOldUntouched("rs: config get left older DB schema/user_version/auth/WAL unchanged");
  rmSync(oldPath, { force: true });
}

// =========================================================================
// 3. Unsupervised server: endpoint file, /api/cli/hello, live CLI write,
//    bogus proof refusal, multi-server ambiguity + --instance, SIGTERM cleanup
// =========================================================================
for (const side of SIDES) {
  const dbFile = dbFileFor(side);
  const port = PORTS[side];
  const stalePath = endpointFilePath(side, 999999);
  writeFileSync(
    stalePath,
    JSON.stringify({
      pid: 999999,
      baseUrl: `http://127.0.0.1:${port}`,
      instanceId: "dead-inst",
      dbFile,
      version: VERSION,
      startedAt: "2026-01-01T00:00:00.000Z",
    }),
  );

  const server = spawnServer(side, port);
  const epPath = endpointFilePath(side, server.pid);
  try {
    const ready = await waitFor(async () => {
      if (!existsSync(epPath)) return false;
      const h = await rawHttp(port, "/api/health");
      return h.status === 200;
    }, 15_000);
    check(`${side}: unsupervised server started and published endpoint file`, Boolean(ready));

    check(`${side}: stale dead-PID endpoint file pruned on startup`, !existsSync(stalePath));

    const mode = statSync(epPath).mode & 0o777;
    check(`${side}: endpoint file mode is 0600`, mode === 0o600, { mode: mode.toString(8) });

    const ep = JSON.parse(readFileSync(epPath, "utf8"));
    check(
      `${side}: unsupervised endpoint JSON fields valid and helloPort omitted`,
      ep.pid === server.pid &&
        ep.baseUrl === `http://127.0.0.1:${port}` &&
        ep.dbFile === dbFile &&
        typeof ep.instanceId === "string" &&
        ep.instanceId.length > 0 &&
        ep.version === VERSION &&
        typeof ep.startedAt === "string" &&
        ep.helloPort === undefined,
      ep,
    );

    const token = readAuthToken(side);
    const nonce = "0123456789abcdef_hello_test";
    const okHello = await rawHttp(port, `/api/cli/hello?nonce=${nonce}`);
    const expectedProof = hmacProof(token, nonce, ep.instanceId, port);
    check(
      `${side}: /api/cli/hello returns 200 with valid HMAC proof and ACAO=null`,
      okHello.status === 200 &&
        okHello.acao === "null" &&
        okHello.json?.ok === true &&
        okHello.json?.data?.instanceId === ep.instanceId &&
        okHello.json?.data?.dbFile === dbFile &&
        okHello.json?.data?.version === VERSION &&
        okHello.json?.data?.proof === expectedProof,
      { status: okHello.status, acao: okHello.acao, ok: okHello.json?.ok, dbFile: okHello.json?.data?.dbFile },
    );

    const badNonce = await rawHttp(port, "/api/cli/hello?nonce=short");
    check(
      `${side}: /api/cli/hello rejects short nonce with 400 + ACAO=null`,
      badNonce.status === 400 && badNonce.acao === "null",
      { status: badNonce.status, acao: badNonce.acao },
    );

    for (const [label, hdrs] of [
      ["Origin", { Origin: "http://evil.test" }],
      ["Sec-Fetch-Mode", { "Sec-Fetch-Mode": "cors" }],
      ["X-Forwarded-For", { "X-Forwarded-For": "1.2.3.4" }],
      ["CF-Ray", { "CF-Ray": "abc123" }],
    ]) {
      const blocked = await rawHttp(port, `/api/cli/hello?nonce=${nonce}`, hdrs);
      check(
        `${side}: /api/cli/hello refuses ${label} with 403 + ACAO=null`,
        blocked.status === 403 && blocked.acao === "null",
        { status: blocked.status, acao: blocked.acao },
      );
    }

    // Live CLI config set against running server
    const liveSet = await runCli(side, ["config", "set", "device_name", "live-box"]);
    check(
      `${side}: live CLI config set routes via running server with target line`,
      liveSet.exitCode === 0 &&
        liveSet.stderr.includes(`→ PPM default (${dbFile}) at 127.0.0.1:${port}`) &&
        liveSet.stdout.includes("Updated: device_name = live-box"),
      liveSet,
    );
    const liveGet = await runCli(side, ["config", "get", "device_name"]);
    check(`${side}: config get reflects live server write`, liveGet.exitCode === 0 && liveGet.stdout.includes("device_name = live-box"), liveGet);

    // Live status --all and status --all --json show running PPM process info (and redact secrets)
    const probeProc = Bun.spawn(["/tools/bun", "-e", "await Bun.sleep(15000)", "ppm-status-probe", "--token=supersecret999"], {
      stdout: "ignore",
      stderr: "ignore",
    });
    try {
      const liveAllJson = await runCli(side, ["status", "--all", "--json"]);
      let liveAllParsed = null;
      try {
        liveAllParsed = JSON.parse(liveAllJson.stdout.trim());
      } catch {}
      const validProcEntries =
        Array.isArray(liveAllParsed?.ppm) &&
        liveAllParsed.ppm.some((p) => p.pid === probeProc.pid) &&
        liveAllParsed.ppm.every((p) => typeof p.pid === "number" && typeof p.command === "string" && typeof p.args === "string");
      check(
        `${side}: live status --all --json lists running ppm processes`,
        liveAllJson.exitCode === 0 &&
          typeof liveAllParsed?.tracked === "object" &&
          Array.isArray(liveAllParsed?.cloudflared) &&
          validProcEntries,
        { exitCode: liveAllJson.exitCode, ppmCount: liveAllParsed?.ppm?.length },
      );
      const liveAllHuman = await runCli(side, ["status", "--all"]);
      check(
        `${side}: live status --all prints PPM-related processes listing and redacts secrets`,
        liveAllHuman.exitCode === 0 &&
          liveAllHuman.stdout.includes("PPM system processes") &&
          liveAllHuman.stdout.includes("PPM-related processes (") &&
          liveAllHuman.stdout.includes(`PID ${probeProc.pid}`) &&
          liveAllHuman.stdout.includes("--token=[REDACTED]") &&
          !liveAllHuman.stdout.includes("supersecret999"),
        { exitCode: liveAllHuman.exitCode, stdout: liveAllHuman.stdout.slice(0, 400) },
      );

      // When pgrep cannot be launched (absent from PATH), both TS and Rust return empty arrays.
      const noPgrepJson = await runCli(side, ["status", "--all", "--json"], { PATH: "/tools" });
      let noPgrepParsed = null;
      try {
        noPgrepParsed = JSON.parse(noPgrepJson.stdout.trim());
      } catch {}
      check(
        `${side}: status --all --json returns empty ppm/cloudflared when pgrep is absent from PATH`,
        noPgrepJson.exitCode === 0 &&
          Array.isArray(noPgrepParsed?.ppm) &&
          noPgrepParsed.ppm.length === 0 &&
          Array.isArray(noPgrepParsed?.cloudflared) &&
          noPgrepParsed.cloudflared.length === 0,
        { exitCode: noPgrepJson.exitCode, ppm: noPgrepParsed?.ppm, cloudflared: noPgrepParsed?.cloudflared },
      );
    } finally {
      await stopProc(probeProc);
    }

    // Human status with live daemon + shareUrl prints identical scannable terminal QR after Share line.
    const statusJsonPath = join(HOMES[side], "status.json");
    const testShareUrl = "https://example-share.trycloudflare.com";
    writeFileSync(
      statusJsonPath,
      JSON.stringify({
        pid: server.pid,
        port,
        host: "127.0.0.1",
        state: "running",
        shareUrl: testShareUrl,
      }),
    );
    try {
      const shareStatus = await runCli(side, ["status"]);
      const shareIdx = shareStatus.rawStdout.indexOf(`Share:   ${testShareUrl}`);
      const qrBlock = shareIdx >= 0 ? shareStatus.rawStdout.slice(shareIdx) : "";
      check(
        `${side}: human status with shareUrl prints terminal QR after Share line`,
        shareStatus.exitCode === 0 &&
          shareIdx >= 0 &&
          qrBlock.includes("\x1b[40m  \x1b[0m") &&
          qrBlock.includes("\x1b[47m  \x1b[0m"),
        { exitCode: shareStatus.exitCode, hasShare: shareIdx >= 0, hasDark: qrBlock.includes("\x1b[40m  \x1b[0m") },
      );
      if (side === "ts") {
        globalThis.__tsShareQrBlock = qrBlock;
      } else {
        check(
          "paired: human status terminal QR block matches TS qrcode-terminal byte-for-byte",
          globalThis.__tsShareQrBlock === qrBlock,
          { tsLen: globalThis.__tsShareQrBlock?.length, rsLen: qrBlock.length },
        );
      }
    } finally {
      rmSync(statusJsonPath, { force: true });
    }

    // Bogus proof server + multi-server ambiguity + --instance disambiguation
    const fakeSrv = startFakeHelloServer("fake-inst-1");
    const sleeper = Bun.spawn(["sleep", "30"], { stdout: "ignore", stderr: "ignore" });
    const fakeEpPath = endpointFilePath(side, sleeper.pid);
    try {
      writeFileSync(
        fakeEpPath,
        JSON.stringify({
          pid: sleeper.pid,
          baseUrl: `http://127.0.0.1:${fakeSrv.port}`,
          instanceId: "fake-inst-1",
          dbFile,
          version: VERSION,
          startedAt: new Date().toISOString(),
        }),
      );

      // Selecting the bogus server via --instance must fail closed on bad proof (no direct write)
      const bogusRes = await runCli(side, ["--instance", String(sleeper.pid), "config", "set", "device_name", "bogus-write"]);
      check(
        `${side}: bogus proof server refused fail-closed`,
        bogusRes.exitCode !== 0 && bogusRes.stderr.includes("did not prove it holds"),
        bogusRes,
      );
      const afterBogus = await runCli(side, ["config", "get", "device_name"]);
      check(`${side}: bogus proof refusal left DB untouched`, afterBogus.stdout.includes("device_name = live-box"), afterBogus);

      // Without --instance, 2 live servers sharing the DB must be refused listing both PIDs
      const ambig = await runCli(side, ["config", "set", "device_name", "ambig-write"]);
      check(
        `${side}: two live servers without --instance refused listing both PIDs`,
        ambig.exitCode !== 0 &&
          ambig.stderr.includes(`2 PPM servers share ${dbFile}`) &&
          ambig.stderr.includes(String(server.pid)) &&
          ambig.stderr.includes(String(sleeper.pid)),
        ambig,
      );

      // With --instance <realPid>, write succeeds against the real server
      const disambig = await runCli(side, ["--instance", String(server.pid), "config", "set", "device_name", "disambiguated-box"]);
      check(
        `${side}: --instance <realPid> disambiguates and writes cleanly`,
        disambig.exitCode === 0 &&
          disambig.stderr.includes(`→ PPM default (${dbFile}) at 127.0.0.1:${port}`) &&
          disambig.stdout.includes("Updated: device_name = disambiguated-box"),
        disambig,
      );
    } finally {
      try { rmSync(fakeEpPath, { force: true }); } catch {}
      await stopProc(sleeper);
      fakeSrv.stop();
    }
  } finally {
    await stopProc(server);
  }

  check(`${side}: SIGTERM cleanly removes unsupervised endpoint file`, !existsSync(epPath));
}

// =========================================================================
// 4. Supervised server (__serve__ 0 127.0.0.1): dedicated helloPort security split
// =========================================================================
for (const side of SIDES) {
  const dbFile = dbFileFor(side);
  const server = spawnServer(side, 0);
  const epPath = endpointFilePath(side, server.pid);
  try {
    const ep = await waitFor(() => {
      if (!existsSync(epPath)) return null;
      try {
        return JSON.parse(readFileSync(epPath, "utf8"));
      } catch {
        return null;
      }
    }, 15_000);
    check(`${side}: supervised server published endpoint file`, Boolean(ep));
    const mainPort = ep ? Number(new URL(ep.baseUrl).port) : 0;
    const helloPort = ep?.helloPort;
    check(
      `${side}: supervised endpoint publishes distinct helloPort`,
      Number.isInteger(mainPort) && mainPort > 0 && Number.isInteger(helloPort) && helloPort > 0 && helloPort !== mainPort,
      { mainPort, helloPort },
    );

    const nonce = "supervised_nonce_0123456789";
    const mainHello = await rawHttp(mainPort, `/api/cli/hello?nonce=${nonce}`);
    check(
      `${side}: supervised main port refuses /api/cli/hello with 403 + ACAO=null`,
      mainHello.status === 403 &&
        mainHello.acao === "null" &&
        mainHello.json?.error === "Not answered on the port the network reaches; the ppm command line asks this server's own loopback port",
      { status: mainHello.status, acao: mainHello.acao, error: mainHello.json?.error },
    );

    const token = readAuthToken(side);
    const dedHello = await rawHttp(helloPort, `/api/cli/hello?nonce=${nonce}`);
    const expectedProof = hmacProof(token, nonce, ep.instanceId, mainPort);
    check(
      `${side}: supervised helloPort returns 200 with proof signed over mainPort`,
      dedHello.status === 200 &&
        dedHello.acao === "null" &&
        dedHello.json?.ok === true &&
        dedHello.json?.data?.proof === expectedProof,
      { status: dedHello.status, acao: dedHello.acao, ok: dedHello.json?.ok },
    );

    const supSet = await runCli(side, ["config", "set", "device_name", "supervised-box"]);
    check(
      `${side}: CLI proves via helloPort and writes to supervised mainPort`,
      supSet.exitCode === 0 &&
        supSet.stderr.includes(`→ PPM default (${dbFile}) at 127.0.0.1:${mainPort}`) &&
        supSet.stdout.includes("Updated: device_name = supervised-box"),
      supSet,
    );
    const supGet = await runCli(side, ["config", "get", "device_name"]);
    check(`${side}: config get confirms supervised write`, supGet.exitCode === 0 && supGet.stdout.includes("device_name = supervised-box"), supGet);
  } finally {
    await stopProc(server);
  }
  check(`${side}: SIGTERM cleanly removes supervised endpoint file`, !existsSync(epPath));
}

// =========================================================================
// 5. Named profile (--profile dev) isolation offline + live
// =========================================================================
for (const side of SIDES) {
  const devPort = DEV_PORTS[side];
  const devOff = await runCli(side, ["--profile", "dev", "config", "set", "device_name", "dev-offline"]);
  check(
    `${side}: --profile dev offline config set targets ppm.dev.db`,
    devOff.exitCode === 0 && devOff.stderr.includes("No PPM is running on ppm.dev.db; written directly"),
    devOff,
  );
  const envDevGet = await runCli(side, ["config", "get", "device_name"], { PPM_PROFILE: "dev" });
  check(`${side}: PPM_PROFILE=dev reads ppm.dev.db`, envDevGet.exitCode === 0 && envDevGet.stdout.includes("device_name = dev-offline"), envDevGet);
  const overrideDefGet = await runCli(side, ["--profile", "default", "config", "get", "device_name"], { PPM_PROFILE: "dev" });
  check(`${side}: --profile default overrides PPM_PROFILE=dev`, overrideDefGet.exitCode === 0 && overrideDefGet.stdout.includes("device_name = supervised-box"), overrideDefGet);
  const defCheck = await runCli(side, ["config", "get", "device_name"]);
  check(`${side}: --profile dev write did not touch default DB`, defCheck.stdout.includes("device_name = supervised-box"), defCheck);

  const devServer = spawnServer(side, devPort, "dev");
  const devEpPath = endpointFilePath(side, devServer.pid, "dev");
  try {
    const ready = await waitFor(async () => {
      if (!existsSync(devEpPath)) return false;
      const h = await rawHttp(devPort, "/api/health");
      return h.status === 200;
    }, 15_000);
    check(`${side}: dev profile server published server-endpoint.ppm.dev.db.<pid>.json`, Boolean(ready));

    const devLive = await runCli(side, ["--profile", "dev", "config", "set", "device_name", "dev-live"]);
    check(
      `${side}: --profile dev live CLI routes to dev server`,
      devLive.exitCode === 0 &&
        devLive.stderr.includes(`→ PPM dev (ppm.dev.db) at 127.0.0.1:${devPort}`) &&
        devLive.stdout.includes("Updated: device_name = dev-live"),
      devLive,
    );
    const devGet = await runCli(side, ["--profile", "dev", "config", "get", "device_name"]);
    check(`${side}: --profile dev config get reads dev-live`, devGet.exitCode === 0 && devGet.stdout.includes("device_name = dev-live"), devGet);
  } finally {
    await stopProc(devServer);
  }
  check(`${side}: SIGTERM cleanly removes dev endpoint file`, !existsSync(devEpPath));
}

console.log(`\nSUMMARY: ${passed} passed, ${failed} failed`);
if (failed > 0) process.exit(1);
