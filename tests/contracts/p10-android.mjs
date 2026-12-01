// Paired contract fixture for P10 Android family (19 HTTP routes + /ws/android).
// Exercises BOTH disabled-by-default (pass 1) and enabled (pass 2) with disposable fake SDK,
// fake loopback @grpc/grpc-js EmulatorController, and fake ffmpeg — never touches real adb/emulator.
import { existsSync, mkdirSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

if (process.env.ANDROID_DISABLE_SCRATCH_AUTH === "1") {
  const { Database } = await import("bun:sqlite");
  for (const [p, table] of [
    ["/scratch/reference/ppm.db", "config"],
    ["/scratch/rust/ppm-rs.db", "settings"],
  ]) {
    const db = new Database(p);
    const row = db.query(`SELECT value FROM ${table} WHERE key = ?`).get("auth");
    const cur = row ? JSON.parse(row.value) : {};
    cur.enabled = false;
    db.query(`INSERT OR REPLACE INTO ${table} (key, value) VALUES (?, ?)`).run("auth", JSON.stringify(cur));
    db.close();
  }
  process.exit(0);
}

const { call, tokens: TOKENS } = await import("./basic-lib.mjs");

const TS_PORT = Number(process.env.PPM_TS_PORT || 8111);
const RS_PORT = Number(process.env.PPM_RS_PORT || 8112);
const BASES = { ts: `http://127.0.0.1:${TS_PORT}`, rs: `http://127.0.0.1:${RS_PORT}` };
const WS_BASES = { ts: `ws://127.0.0.1:${TS_PORT}`, rs: `ws://127.0.0.1:${RS_PORT}` };
const HOMES = { ts: "/scratch/reference", rs: "/scratch/rust" };
const AVD_HOMES = { ts: "/scratch/ts-avd", rs: "/scratch/rs-avd" };
const ENABLED_PHASE = process.env.ANDROID_ENABLED_PHASE === "1";
const NO_AUTH_PHASE = process.env.ANDROID_NO_AUTH_PHASE === "1";

let pass = 0;
let fail = 0;

function check(label, ok, detail = "") {
  if (ok) {
    pass++;
    console.log(`PASS ${label}`);
  } else {
    fail++;
    console.error(`FAIL ${label}:`, typeof detail === "string" ? detail : JSON.stringify(detail));
  }
}

async function rawFetch(side, path, opts = {}) {
  const headers = { ...(opts.headers || {}) };
  if (opts.auth !== false) headers.Authorization = `Bearer ${TOKENS[side]}`;
  const res = await fetch(`${BASES[side]}${path}`, {
    method: opts.method || "GET",
    headers,
    body: opts.body,
  });
  const ct = res.headers.get("content-type") || "";
  let body;
  if (opts.binary) {
    body = new Uint8Array(await res.arrayBuffer());
  } else {
    const text = await res.text();
    try { body = JSON.parse(text); } catch { body = text; }
  }
  return { status: res.status, ct, headers: Object.fromEntries(res.headers.entries()), body };
}

async function compare(label, path, method = "GET", body = undefined, opts = {}) {
  const [ts, rs] = await Promise.all([
    call("ts", path, method, body),
    call("rs", path, method, body),
  ]);
  const norm = opts.normalize || ((x) => x);
  const nt = norm(ts, "ts");
  const nr = norm(rs, "rs");
  const same = nt.status === nr.status && JSON.stringify(nt.body) === JSON.stringify(nr.body);
  check(`${method} ${path} ${label} -> ${ts.status}`, same, { ts: nt, rs: nr });
  return [ts, rs];
}

function wsUpgradeStatus(side, path) {
  return new Promise((resolve) => {
    const req = new Request(`${BASES[side]}${path}`, {
      headers: {
        Upgrade: "websocket",
        Connection: "Upgrade",
        "Sec-WebSocket-Key": "dGhlIHNhbXBsZSBub25jZQ==",
        "Sec-WebSocket-Version": "13",
      },
    });
    fetch(req)
      .then((r) => resolve(r.status))
      .catch(() => resolve(0));
  });
}

function openWs(side, path) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(`${WS_BASES[side]}${path}`);
    ws.binaryType = "arraybuffer";
    const msgs = [];
    const bins = [];
    let closeInfo = null;
    const closeWaiters = [];
    ws.addEventListener("message", (ev) => {
      if (typeof ev.data === "string") {
        try { msgs.push(JSON.parse(ev.data)); } catch { msgs.push({ _raw: ev.data }); }
      } else {
        bins.push(new Uint8Array(ev.data));
      }
    });
    ws.addEventListener("close", (ev) => {
      closeInfo = { code: ev.code, reason: ev.reason };
      while (closeWaiters.length) closeWaiters.shift()(closeInfo);
    });
    ws.addEventListener("open", () => {
      resolve({
        ws,
        msgs,
        bins,
        send(obj) { ws.send(typeof obj === "string" ? obj : JSON.stringify(obj)); },
        close() { try { ws.close(); } catch {} },
        waitClose(ms = 2000) {
          if (closeInfo) return Promise.resolve(closeInfo);
          return new Promise((res) => {
            const t = setTimeout(() => res(null), ms);
            closeWaiters.push((info) => { clearTimeout(t); res(info); });
          });
        },
        async waitFor(pred, ms = 3500) {
          const end = Date.now() + ms;
          while (Date.now() < end) {
            if (pred()) return true;
            await Bun.sleep(20);
          }
          return pred();
        },
      });
    });
    ws.addEventListener("error", () => reject(new Error(`WS error ${side} ${path}`)));
  });
}

async function pollOp(side, opId, ms = 8000) {
  const end = Date.now() + ms;
  let last = null;
  while (Date.now() < end) {
    last = await call(side, `/api/android/operations/${opId}`);
    const st = last.body?.data?.state;
    if (st && st !== "pending" && st !== "running") return last;
    await Bun.sleep(40);
  }
  return last;
}

function normSidePaths(v) {
  return JSON.parse(JSON.stringify(v).replaceAll("/scratch/ts-avd", "/scratch/<side>-avd").replaceAll("/scratch/rs-avd", "/scratch/<side>-avd"));
}

if (NO_AUTH_PHASE) {
  // =========================================================================
  // PASS 3: ANDROID_EMULATOR_ENABLED=1 with PPM auth disabled (revoked access)
  // =========================================================================
  const [capTs, capRs] = await Promise.all([
    call("ts", "/api/android/capabilities"),
    call("rs", "/api/android/capabilities"),
  ]);
  check("no-auth GET /capabilities reports authRequired=false on both",
    capTs.status === 200 && capRs.status === 200
      && capTs.body?.data?.authRequired === false && capRs.body?.data?.authRequired === false,
    { ts: capTs.body?.data?.authRequired, rs: capRs.body?.data?.authRequired });

  const [avdTs, avdRs] = await Promise.all([
    call("ts", "/api/android/avds", "POST", { name: "Blocked", systemImage: "x", deviceProfile: "y" }),
    call("rs", "/api/android/avds", "POST", { name: "Blocked", systemImage: "x", deviceProfile: "y" }),
  ]);
  check("revoked auth refuses POST /avds with 403 on both",
    avdTs.status === 403 && avdRs.status === 403 && JSON.stringify(avdTs.body) === JSON.stringify(avdRs.body),
    { ts: avdTs, rs: avdRs });

  const [shotTs, shotRs] = await Promise.all([
    call("ts", "/api/android/devices/1:8554/screenshot"),
    call("rs", "/api/android/devices/1:8554/screenshot"),
  ]);
  check("revoked auth refuses GET /devices/:id/screenshot with 403 on both",
    shotTs.status === 403 && shotRs.status === 403 && JSON.stringify(shotTs.body) === JSON.stringify(shotRs.body),
    { ts: shotTs, rs: shotRs });

  const wsTs = await wsUpgradeStatus("ts", "/ws/android");
  const wsRs = await wsUpgradeStatus("rs", "/ws/android");
  check("revoked auth refuses /ws/android upgrade with 403 on both",
    wsTs === 403 && wsRs === 403, { ts: wsTs, rs: wsRs });

  console.log(`SUMMARY p10-android (no-auth): ${pass} pass, ${fail} fail`);
  process.exit(fail > 0 ? 1 : 0);
}

if (!ENABLED_PHASE) {
  // =========================================================================
  // PASS 1: ANDROID_EMULATOR_ENABLED unset (OFF by default)
  // =========================================================================
  for (const [m, p] of [
    ["GET", "/api/android/capabilities"],
    ["GET", "/api/android/devices"],
    ["POST", "/api/android/avds/a1/start"],
    ["GET", "/api/android/operations/o1"],
    ["POST", "/api/android/operations/o1/cancel"],
    ["POST", "/api/android/devices/d1/stop"],
    ["GET", "/api/android/devices/d1/log"],
    ["POST", "/api/android/devices/d1/sessions"],
    ["GET", "/api/android/devices/d1/screenshot"],
    ["GET", "/api/android/devices/d1/clipboard"],
    ["POST", "/api/android/devices/d1/clipboard"],
    ["POST", "/api/android/devices/d1/apk"],
    ["POST", "/api/android/devices/d1/apk/project"],
    ["GET", "/api/android/projects/p1/apks"],
    ["GET", "/api/android/system-images"],
    ["GET", "/api/android/device-profiles"],
    ["POST", "/api/android/avds"],
    ["POST", "/api/android/avds/a1/wipe"],
    ["DELETE", "/api/android/avds/a1"],
  ]) {
    const [ts, rs] = await Promise.all([
      rawFetch("ts", p, { method: m, auth: false }),
      rawFetch("rs", p, { method: m, auth: false }),
    ]);
    check(`unauth ${m} ${p} -> 401`, ts.status === 401 && rs.status === 401, { ts: ts.status, rs: rs.status });
  }

  // Wrong methods match TS (404 for non-GET, app-shell 200 for GET on POST-only route)
  for (const m of ["POST", "PUT", "PATCH", "DELETE"]) {
    await compare(`wrong method ${m} /capabilities`, "/api/android/capabilities", m, {});
  }
  await compare("wrong method GET /avds falls through to app shell", "/api/android/avds", "GET", undefined, {
    normalize: (r) => ({ status: r.status, body: typeof r.body === "string" && r.body.includes("<html") ? "<shell>" : r.body }),
  });

  // Capabilities answers while disabled without probing SDK
  await compare("disabled capabilities", "/api/android/capabilities", "GET", undefined, {
    normalize: (r) => ({ ...r, body: normSidePaths(r.body) }),
  });

  // Disabled feature returns 404 on every other route and on /ws/android
  await compare("GET /devices disabled -> 404", "/api/android/devices");
  await compare("GET /system-images disabled -> 404", "/api/android/system-images");
  await compare("GET /device-profiles disabled -> 404", "/api/android/device-profiles");
  await compare("POST /avds disabled -> 404", "/api/android/avds", "POST", {});
  await compare("GET /operations/x disabled -> 404", "/api/android/operations/x");
  const wsOffTs = await wsUpgradeStatus("ts", `/ws/android?token=${TOKENS.ts}`);
  const wsOffRs = await wsUpgradeStatus("rs", `/ws/android?token=${TOKENS.rs}`);
  check("ws /ws/android disabled returns 404 (TS==Rust)", wsOffTs === 404 && wsOffRs === 404, { wsOffTs, wsOffRs });
  const wsNoAuthTs = await wsUpgradeStatus("ts", "/ws/android");
  const wsNoAuthRs = await wsUpgradeStatus("rs", "/ws/android");
  check("ws /ws/android without token returns 401 (TS==Rust)", wsNoAuthTs === 401 && wsNoAuthRs === 401, { wsNoAuthTs, wsNoAuthRs });

  console.log(`SUMMARY p10-android (disabled): ${pass} pass, ${fail} fail`);
  if (fail > 0) process.exit(1);
  process.exit(0);
}

// =========================================================================
// PASS 2: ANDROID_EMULATOR_ENABLED=1 with disposable fake SDK + gRPC + ffmpeg
// =========================================================================

// 1. Capabilities, system-images, device-profiles
await compare("enabled capabilities with fake SDK & ffmpeg", "/api/android/capabilities", "GET", undefined, {
  normalize: (r) => ({ ...r, body: normSidePaths(r.body) }),
});
await compare("GET /system-images", "/api/android/system-images");
await compare("GET /device-profiles", "/api/android/device-profiles");

// Cross-origin rejection on control routes
{
  const cross = {};
  for (const side of ["ts", "rs"]) {
    cross[side] = await rawFetch(side, "/api/android/avds", {
      method: "POST",
      headers: { "Content-Type": "application/json", Origin: "https://evil.example" },
      body: JSON.stringify({ name: "X", systemImage: "a", deviceProfile: "b" }),
    });
  }
  check("POST /avds rejects cross-origin with 403 on both",
    cross.ts.status === 403 && cross.rs.status === 403 && JSON.stringify(cross.ts.body) === JSON.stringify(cross.rs.body),
    cross);
}

// 2. AVD create validation + valid creation (TestPhone + SecondPhone)
await compare("POST /avds missing fields -> 400", "/api/android/avds", "POST", { name: "OnlyName" });
await compare("POST /avds invalid name -> 400", "/api/android/avds", "POST", {
  name: "-bad name!",
  systemImage: "system-images;android-35;google_apis;x86_64",
  deviceProfile: "pixel_9",
});
await compare("POST /avds unknown image -> 400", "/api/android/avds", "POST", {
  name: "TestPhone",
  systemImage: "system-images;android-99;missing;x86_64",
  deviceProfile: "pixel_9",
});

const normAvdCreate = (r) => {
  const b = normSidePaths(r.body);
  if (b?.data?.avd?.avdId) b.data.avd.avdId = "<avdId>";
  return { status: r.status, body: b };
};
const [avd1Ts, avd1Rs] = await compare("POST /avds creates TestPhone with hw.keyboard=yes", "/api/android/avds", "POST", {
  name: "TestPhone",
  systemImage: "system-images;android-35;google_apis;x86_64",
  deviceProfile: "pixel_9",
  ramMb: 4096,
  storageMb: 8192,
  sdCardMb: 256,
}, { normalize: normAvdCreate });
const avd1 = { ts: avd1Ts.body?.data?.avd?.avdId, rs: avd1Rs.body?.data?.avd?.avdId };
check("created TestPhone has hardwareKeyboard=true on both",
  avd1Ts.body?.data?.avd?.hardwareKeyboard === true && avd1Rs.body?.data?.avd?.hardwareKeyboard === true,
  { ts: avd1Ts.body, rs: avd1Rs.body });

await compare("POST /avds duplicate TestPhone -> 400", "/api/android/avds", "POST", {
  name: "TestPhone",
  systemImage: "system-images;android-35;google_apis;x86_64",
  deviceProfile: "pixel_9",
});

const [avd2Ts, avd2Rs] = await compare("POST /avds creates SecondPhone", "/api/android/avds", "POST", {
  name: "SecondPhone",
  systemImage: "system-images;android-35;google_apis;x86_64",
  deviceProfile: "pixel_9",
}, { normalize: normAvdCreate });
const avd2 = { ts: avd2Ts.body?.data?.avd?.avdId, rs: avd2Rs.body?.data?.avd?.avdId };

await compare("GET /devices lists stopped AVDs", "/api/android/devices", "GET", undefined, {
  normalize: (r) => ({
    status: r.status,
    body: {
      ...r.body,
      data: {
        devices: (r.body?.data?.devices || []).map((d) => ({ ...d, avdId: "<avdId>" })),
      },
    },
  }),
});

// 3. Start TestPhone -> operationId -> poll until succeeded
await compare("POST /avds/missing/start -> 404", "/api/android/avds/missing-avd/start", "POST", {});
const startRes = {};
const opDone = {};
for (const side of ["ts", "rs"]) {
  startRes[side] = await call(side, `/api/android/avds/${avd1[side]}/start`, "POST", {});
  const opId = startRes[side].body?.data?.operationId;
  opDone[side] = opId ? await pollOp(side, opId) : null;
}
check("POST /avds/:id/start boots fake emulator and operation succeeds on both",
  startRes.ts.status === 200 && startRes.rs.status === 200
    && opDone.ts?.body?.data?.state === "succeeded" && opDone.rs?.body?.data?.state === "succeeded"
    && opDone.ts?.body?.data?.result?.generation === 1 && opDone.rs?.body?.data?.result?.generation === 1
    && opDone.ts?.body?.data?.result?.adbSerial === "emulator-5554"
    && opDone.rs?.body?.data?.result?.adbSerial === "emulator-5554",
  { startRes, tsOp: opDone.ts?.body, rsOp: opDone.rs?.body });

// Cannot cancel already-finished operation -> 409
{
  const canFin = {};
  for (const side of ["ts", "rs"]) {
    canFin[side] = await call(side, `/api/android/operations/${startRes[side].body.data.operationId}/cancel`, "POST", {});
  }
  check("POST /operations/:id/cancel finished op -> 409 on both",
    canFin.ts.status === 409 && canFin.rs.status === 409 && JSON.stringify(canFin.ts.body) === JSON.stringify(canFin.rs.body),
    canFin);
}
await compare("GET /operations/missing -> 404", "/api/android/operations/missing-op");
await compare("POST /operations/missing/cancel -> 404", "/api/android/operations/missing-op/cancel", "POST", {});

// Max concurrent limit (default 1) refuses starting SecondPhone -> 409
{
  const lim = {};
  for (const side of ["ts", "rs"]) {
    lim[side] = await call(side, `/api/android/avds/${avd2[side]}/start`, "POST", {});
  }
  check("POST /avds/SecondPhone/start refused by max_concurrent=1 -> 409 on both",
    lim.ts.status === 409 && lim.rs.status === 409 && JSON.stringify(lim.ts.body) === JSON.stringify(lim.rs.body),
    lim);
}

// Verify running device in GET /devices + capture deviceId
const devId = {};
{
  const dList = {};
  for (const side of ["ts", "rs"]) {
    dList[side] = await call(side, "/api/android/devices");
    const run = dList[side].body?.data?.devices?.find((d) => d.name === "TestPhone");
    devId[side] = run?.runtime?.deviceId;
  }
  const normList = (r) => ({
    status: r.status,
    body: {
      ...r.body,
      data: {
        devices: (r.body?.data?.devices || []).map((d) => ({
          ...d,
          avdId: "<avdId>",
          runtime: d.runtime ? { ...d.runtime, deviceId: "<deviceId>" } : null,
        })),
      },
    },
  });
  check("GET /devices shows TestPhone ready and ownedByPpm=true (TS==Rust)",
    !!devId.ts && !!devId.rs && JSON.stringify(normList(dList.ts)) === JSON.stringify(normList(dList.rs)),
    { ts: normList(dList.ts), rs: normList(dList.rs) });
}

// 4. Device log, screenshot, clipboard
{
  const logs = {};
  for (const side of ["ts", "rs"]) logs[side] = await call(side, `/api/android/devices/${devId[side]}/log`);
  check("GET /devices/:id/log returns fake emulator stdout/stderr lines on both",
    logs.ts.status === 200 && logs.rs.status === 200
      && logs.ts.body?.data?.lines?.some((l) => l.includes("fake-emulator"))
      && logs.rs.body?.data?.lines?.some((l) => l.includes("fake-emulator")),
    logs);
}

{
  const shots = {};
  for (const side of ["ts", "rs"]) {
    shots[side] = await rawFetch(side, `/api/android/devices/${devId[side]}/screenshot`, { binary: true });
  }
  const isPng = (b) => b && b.length > 8 && b[0] === 0x89 && b[1] === 0x50 && b[2] === 0x4e && b[3] === 0x47;
  check("GET /devices/:id/screenshot returns PNG with attachment & size header on both",
    shots.ts.status === 200 && shots.rs.status === 200
      && shots.ts.ct === "image/png" && shots.rs.ct === "image/png"
      && shots.ts.headers["x-android-screenshot-size"] === "320x640"
      && shots.rs.headers["x-android-screenshot-size"] === "320x640"
      && (shots.ts.headers["content-disposition"] || "").startsWith('attachment; filename="TestPhone-')
      && (shots.rs.headers["content-disposition"] || "").startsWith('attachment; filename="TestPhone-')
      && isPng(shots.ts.body) && isPng(shots.rs.body)
      && Buffer.from(shots.ts.body).equals(Buffer.from(shots.rs.body)),
    { ts: { status: shots.ts.status, headers: shots.ts.headers, len: shots.ts.body?.length }, rs: { status: shots.rs.status, headers: shots.rs.headers, len: shots.rs.body?.length } });
}

{
  const cbInit = {};
  const cbBad = {};
  const cbBig = {};
  const cbSet = {};
  const cbGet = {};
  for (const side of ["ts", "rs"]) {
    cbInit[side] = await call(side, `/api/android/devices/${devId[side]}/clipboard`);
    cbBad[side] = await call(side, `/api/android/devices/${devId[side]}/clipboard`, "POST", {});
    cbBig[side] = await call(side, `/api/android/devices/${devId[side]}/clipboard`, "POST", { text: "x".repeat(65 * 1024) });
    cbSet[side] = await call(side, `/api/android/devices/${devId[side]}/clipboard`, "POST", { text: "Tiếng Việt 😀" });
    cbGet[side] = await call(side, `/api/android/devices/${devId[side]}/clipboard`);
  }
  check("GET /clipboard returns initial text on both",
    cbInit.ts.status === 200 && cbInit.rs.status === 200 && JSON.stringify(cbInit.ts.body) === JSON.stringify(cbInit.rs.body), cbInit);
  check("POST /clipboard missing text -> 400 on both",
    cbBad.ts.status === 400 && JSON.stringify(cbBad.ts.body) === JSON.stringify(cbBad.rs.body), cbBad);
  check("POST /clipboard > 64 KiB -> 413 on both",
    cbBig.ts.status === 413 && JSON.stringify(cbBig.ts.body) === JSON.stringify(cbBig.rs.body), cbBig);
  check("POST + GET /clipboard roundtrips UTF-8 emoji on both",
    cbSet.ts.status === 200 && JSON.stringify(cbSet.ts.body) === JSON.stringify(cbSet.rs.body)
      && cbGet.ts.body?.data?.text === "Tiếng Việt 😀"
      && JSON.stringify(cbGet.ts.body) === JSON.stringify(cbGet.rs.body),
    { cbSet, cbGet });
}

// 5. Session nonce minting + /ws/android lifecycle
await compare("POST /devices/missing/sessions -> 404", "/api/android/devices/99999:9999/sessions", "POST", {});

const sess = {};
for (const side of ["ts", "rs"]) {
  sess[side] = await call(side, `/api/android/devices/${devId[side]}/sessions`, "POST", {});
}
check("POST /devices/:id/sessions mints nonce + generation + hardwareKeyboard on both",
  sess.ts.status === 200 && sess.rs.status === 200
    && typeof sess.ts.body?.data?.nonce === "string" && typeof sess.rs.body?.data?.nonce === "string"
    && sess.ts.body.data.generation === 1 && sess.rs.body.data.generation === 1
    && sess.ts.body.data.hardwareKeyboard === true && sess.rs.body.data.hardwareKeyboard === true,
  sess);

// Non-JSON first message -> 1008; stale/bad nonce -> 1008
{
  const nonJson = {};
  const badNonce = {};
  for (const side of ["ts", "rs"]) {
    const c1 = await openWs(side, `/ws/android?token=${TOKENS[side]}`);
    c1.send("not-json");
    nonJson[side] = await c1.waitClose();
    const c2 = await openWs(side, `/ws/android?token=${TOKENS[side]}`);
    c2.send({ type: "auth", nonce: "bogus-stale-nonce" });
    badNonce[side] = await c2.waitClose();
  }
  check("ws non-JSON first message closes with 1008 on both",
    nonJson.ts?.code === 1008 && nonJson.rs?.code === 1008 && nonJson.ts.reason === nonJson.rs.reason, nonJson);
  check("ws bad/stale nonce closes with 1008 on both",
    badNonce.ts?.code === 1008 && badNonce.rs?.code === 1008 && badNonce.ts.reason === badNonce.rs.reason, badNonce);
}

// Connect viewer 1 with valid nonce -> ready + codec(avc1.42c01f) + binary 22-byte header keyframe
const v1 = {};
for (const side of ["ts", "rs"]) {
  v1[side] = await openWs(side, `/ws/android?token=${TOKENS[side]}`);
  v1[side].send({ type: "auth", nonce: sess[side].body.data.nonce, quality: "balanced" });
  const ok = await v1[side].waitFor(() =>
    v1[side].msgs.some((m) => m.type === "ready" && m.controller === true)
      && v1[side].msgs.some((m) => (m.type === "ready" || m.type === "codec") && m.codec === "avc1.42c01f")
      && v1[side].bins.length > 0,
  );
  const frame = v1[side].bins[0];
  let hdrOk = false;
  if (frame && frame.length > 22) {
    const dv = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
    const ver = dv.getUint8(0);
    const flags = dv.getUint8(1);
    const payLen = dv.getUint32(18, true);
    hdrOk = ver === 1 && (flags & 1) === 1 && payLen === frame.length - 22;
  }
  check(`v1 received ready(controller=true), codec(avc1.42c01f), and framed H.264 keyframe on ${side}`,
    ok && hdrOk, { msgs: v1[side].msgs, binCount: v1[side].bins.length, frameLen: frame?.length });
}

// Replay consumed nonce -> 1008
{
  const rep = {};
  for (const side of ["ts", "rs"]) {
    const c = await openWs(side, `/ws/android?token=${TOKENS[side]}`);
    c.send({ type: "auth", nonce: sess[side].body.data.nonce });
    rep[side] = await c.waitClose();
  }
  check("ws replayed nonce closes with 1008 (consume-once) on both",
    rep.ts?.code === 1008 && rep.rs?.code === 1008 && rep.ts.reason === rep.rs.reason, rep);
}

// Heartbeat, logcat subscribe, input (touch, key, text, paste, hardware, rotate, input-reset)
for (const side of ["ts", "rs"]) {
  v1[side].send({ type: "heartbeat" });
  const gotHb = await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "heartbeat"));
  check(`heartbeat echoed on ${side}`, gotHb);

  v1[side].send({ type: "logcat", subscribe: true });
  const gotLog = await v1[side].waitFor(() =>
    v1[side].msgs.some((m) => m.type === "log" && m.entries?.some((e) => e.tag === "FakeApp" && e.message === "hello-from-fake-logcat")),
  );
  check(`logcat subscribe delivered parsed threadtime entries on ${side}`, gotLog, v1[side].msgs.filter((m) => m.type === "log"));

  const readyMsg = v1[side].msgs.find((m) => m.type === "ready");
  const ggen = readyMsg?.geometry?.generation ?? 1;
  // Stale geometryGeneration touch is dropped; valid touch + key + ASCII text + non-ASCII paste + hardware + rotate reach fake emulator
  v1[side].send({ type: "touch", geometryGeneration: 999, touches: [{ x: 10, y: 20, id: 0, pressure: 1 }] });
  v1[side].send({ type: "touch", geometryGeneration: ggen, touches: [{ x: 50, y: 60, id: 0, pressure: 1 }] });
  v1[side].send({ type: "key", geometryGeneration: ggen, key: "Enter", action: "press" });
  v1[side].send({ type: "text", text: "hello" });
  v1[side].send({ type: "paste", text: "Xin chào" });
  v1[side].send({ type: "hardware", key: "home" });
  v1[side].send({ type: "input-reset" });

  const gotPasteCb = await v1[side].waitFor(async () => {
    const r = await call(side, `/api/android/devices/${devId[side]}/clipboard`);
    return r.body?.data?.text === "Xin chào";
  });
  check(`non-ASCII paste routed via emulator clipboard on ${side}`, gotPasteCb);

  // Rotate to 90 -> fake emulator switches frame to 640x320 LANDSCAPE -> server broadcasts geometry with incremented generation
  v1[side].send({ type: "rotate", rotation: 90 });
  const gotRot = await v1[side].waitFor(() =>
    v1[side].msgs.some((m) => m.type === "geometry" && m.geometry?.rotation === 90 && m.geometry?.generation > ggen),
  );
  check(`rotate(90) broadcast updated geometry with new generation on ${side}`, gotRot, v1[side].msgs.filter((m) => m.type === "geometry"));

  // Unsubscribe logcat
  v1[side].send({ type: "logcat", subscribe: false });
}

// Second viewer connects, takes control from v1, switches quality to low
const v2 = {};
for (const side of ["ts", "rs"]) {
  const s2 = await call(side, `/api/android/devices/${devId[side]}/sessions`, "POST", {});
  v2[side] = await openWs(side, `/ws/android?token=${TOKENS[side]}`);
  v2[side].send({ type: "auth", nonce: s2.body.data.nonce });
  const ready2 = await v2[side].waitFor(() => v2[side].msgs.some((m) => m.type === "ready" && m.controller === false));
  check(`v2 attached as non-controller on ${side}`, ready2);

  v2[side].send({ type: "take-control" });
  const v2Ctrl = await v2[side].waitFor(() => v2[side].msgs.some((m) => m.type === "controller" && m.controller === true));
  const v1Lost = await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "controller" && m.controller === false));
  check(`v2 took control from v1 on ${side}`, v2Ctrl && v1Lost);

  v2[side].send({ type: "quality", quality: "low" });
  const gotQual = await v2[side].waitFor(() => v2[side].msgs.some((m) => m.type === "quality" && m.quality === "low"));
  check(`v2 quality switch to low broadcast on ${side}`, gotQual);

  v1[side].close();
  v2[side].close();
}

// 6. APK upload, cancel, failure explanation, and project APK discovery + install
{
  const emptyApk = {};
  for (const side of ["ts", "rs"]) {
    emptyApk[side] = await rawFetch(side, `/api/android/devices/${devId[side]}/apk`, { method: "POST" });
  }
  check("POST /devices/:id/apk empty body -> 400 on both",
    emptyApk.ts.status === 400 && emptyApk.rs.status === 400 && JSON.stringify(emptyApk.ts.body) === JSON.stringify(emptyApk.rs.body),
    emptyApk);

  const nonZip = {};
  for (const side of ["ts", "rs"]) {
    nonZip[side] = await rawFetch(side, `/api/android/devices/${devId[side]}/apk?filename=bad.apk`, {
      method: "POST",
      body: "NOT-A-ZIP-FILE-BODY",
    });
  }
  check("POST /devices/:id/apk non-zip body -> 400 and cleans staging on both",
    nonZip.ts.status === 400 && nonZip.rs.status === 400
      && JSON.stringify(nonZip.ts.body) === JSON.stringify(nonZip.rs.body)
      && (!existsSync(`${HOMES.ts}/android/apk-staging`) || readdirSync(`${HOMES.ts}/android/apk-staging`).length === 0)
      && (!existsSync(`${HOMES.rs}/android/apk-staging`) || readdirSync(`${HOMES.rs}/android/apk-staging`).length === 0),
    nonZip);

  const upOk = {};
  const upOp = {};
  for (const side of ["ts", "rs"]) {
    upOk[side] = await rawFetch(side, `/api/android/devices/${devId[side]}/apk?filename=demo.apk`, {
      method: "POST",
      body: "PK\x03\x04FAKE-APK-BYTES!",
    });
    upOp[side] = await pollOp(side, upOk[side].body?.data?.operationId);
  }
  check("POST /devices/:id/apk uploads, installs via adb -s, succeeds, and cleans staging on both",
    upOk.ts.status === 200 && upOk.rs.status === 200
      && upOk.ts.body.data.bytes === 19 && upOk.rs.body.data.bytes === 19
      && upOp.ts.body?.data?.state === "succeeded" && upOp.rs.body?.data?.state === "succeeded"
      && (!existsSync(`${HOMES.ts}/android/apk-staging`) || readdirSync(`${HOMES.ts}/android/apk-staging`).length === 0)
      && (!existsSync(`${HOMES.rs}/android/apk-staging`) || readdirSync(`${HOMES.rs}/android/apk-staging`).length === 0),
    { upOk, tsOp: upOp.ts?.body, rsOp: upOp.rs?.body });

  const abiFail = {};
  for (const side of ["ts", "rs"]) {
    const up = await rawFetch(side, `/api/android/devices/${devId[side]}/apk?filename=arm64.apk`, {
      method: "POST",
      body: "PK\x03\x04FAIL_ABI_PAYLOAD",
    });
    const op = await pollOp(side, up.body?.data?.operationId);
    abiFail[side] = { status: up.status, state: op.body?.data?.state, error: op.body?.data?.error };
  }
  check("POST /devices/:id/apk maps INSTALL_FAILED_NO_MATCHING_ABIS to human error on both",
    abiFail.ts.status === 200 && abiFail.ts.state === "failed"
      && abiFail.ts.error?.includes("x86_64")
      && JSON.stringify(abiFail.ts) === JSON.stringify(abiFail.rs),
    abiFail);

  // Cancel slow install operation
  const slowCancel = {};
  for (const side of ["ts", "rs"]) {
    const up = await rawFetch(side, `/api/android/devices/${devId[side]}/apk?filename=slow-cancel.apk`, {
      method: "POST",
      body: "PK\x03\x04SLOW_CANCEL_APK",
    });
    const opId = up.body?.data?.operationId;
    await Bun.sleep(100);
    const can = await call(side, `/api/android/operations/${opId}/cancel`, "POST", {});
    const after = await call(side, `/api/android/operations/${opId}`);
    slowCancel[side] = { canStatus: can.status, cancelled: can.body?.data?.cancelled, state: after.body?.data?.state };
  }
  check("POST /operations/:id/cancel cancels running adb install on both",
    slowCancel.ts.canStatus === 200 && slowCancel.ts.cancelled === true && slowCancel.ts.state === "cancelled"
      && JSON.stringify(slowCancel.ts) === JSON.stringify(slowCancel.rs),
    slowCancel);

  // Project APKs discovery + install + path confinement
  const projDir = "/scratch/apk-proj";
  mkdirSync(join(projDir, "app/build/outputs/apk/debug"), { recursive: true });
  mkdirSync(join(projDir, "node_modules/ignored"), { recursive: true });
  writeFileSync(join(projDir, "app/build/outputs/apk/debug/app-debug.apk"), "PROJECT-APK-BYTES");
  writeFileSync(join(projDir, "node_modules/ignored/skip.apk"), "IGNORED");
  for (const side of ["ts", "rs"]) {
    await call(side, "/api/projects", "POST", { name: "apk-proj", path: projDir });
  }
  await compare("GET /projects/missing/apks -> 404", "/api/android/projects/no-such-proj/apks");
  await compare("GET /projects/apk-proj/apks finds built APK and prunes node_modules", "/api/android/projects/apk-proj/apks", "GET", undefined, {
    normalize: (r) => ({
      status: r.status,
      body: {
        ...r.body,
        data: { apks: (r.body?.data?.apks || []).map((a) => ({ path: a.path, bytes: a.bytes })) },
      },
    }),
  });

  const trav = {};
  const nonApk = {};
  const projInstall = {};
  for (const side of ["ts", "rs"]) {
    trav[side] = await call(side, `/api/android/devices/${devId[side]}/apk/project`, "POST", { project: "apk-proj", path: "../escape.apk" });
    nonApk[side] = await call(side, `/api/android/devices/${devId[side]}/apk/project`, "POST", { project: "apk-proj", path: "app/build/outputs/apk/debug/readme.txt" });
    const inst = await call(side, `/api/android/devices/${devId[side]}/apk/project`, "POST", { project: "apk-proj", path: "app/build/outputs/apk/debug/app-debug.apk" });
    const op = await pollOp(side, inst.body?.data?.operationId);
    projInstall[side] = { status: inst.status, filename: inst.body?.data?.filename, state: op.body?.data?.state };
  }
  check("POST /apk/project rejects path traversal with 400 on both",
    trav.ts.status === 400 && trav.rs.status === 400 && JSON.stringify(trav.ts.body) === JSON.stringify(trav.rs.body), trav);
  check("POST /apk/project rejects non-.apk with 400 on both",
    nonApk.ts.status === 400 && nonApk.rs.status === 400 && JSON.stringify(nonApk.ts.body) === JSON.stringify(nonApk.rs.body), nonApk);
  check("POST /apk/project installs project APK and succeeds on both",
    projInstall.ts.status === 200 && projInstall.ts.state === "succeeded"
      && JSON.stringify(projInstall.ts) === JSON.stringify(projInstall.rs),
    projInstall);
}

// 7. Stop running emulator (stale generation 409, valid generation 200)
{
  const badGen = {};
  const okStop = {};
  for (const side of ["ts", "rs"]) {
    badGen[side] = await call(side, `/api/android/devices/${devId[side]}/stop?generation=99`, "POST", {});
    okStop[side] = await call(side, `/api/android/devices/${devId[side]}/stop?generation=1`, "POST", {});
  }
  check("POST /devices/:id/stop rejects stale generation with 409 on both",
    badGen.ts.status === 409 && badGen.rs.status === 409 && JSON.stringify(badGen.ts.body) === JSON.stringify(badGen.rs.body), badGen);
  check("POST /devices/:id/stop shuts down fake emulator cleanly on both",
    okStop.ts.status === 200 && okStop.rs.status === 200 && okStop.ts.body?.data?.outcome === "stopped"
      && JSON.stringify(okStop.ts.body) === JSON.stringify(okStop.rs.body),
    okStop);
}

// 8. Wipe AVD allowlist + Delete AVD (confirmName enforcement)
{
  const badWipe = {};
  const okWipe = {};
  const badDel = {};
  const okDel = {};
  for (const side of ["ts", "rs"]) {
    // Seed wipeable and protected files inside stopped TestPhone.avd
    const avdDir = join(AVD_HOMES[side], "TestPhone.avd");
    writeFileSync(join(avdDir, "userdata-qemu.img.qcow2"), "123456");
    writeFileSync(join(avdDir, "userdata.img"), "factory");
    badWipe[side] = await call(side, `/api/android/avds/${avd1[side]}/wipe`, "POST", { confirmName: "WrongName" });
    okWipe[side] = await call(side, `/api/android/avds/${avd1[side]}/wipe`, "POST", { confirmName: "TestPhone" });
    badDel[side] = await call(side, `/api/android/avds/${avd1[side]}`, "DELETE", { confirmName: "WrongName" });
    okDel[side] = await call(side, `/api/android/avds/${avd1[side]}`, "DELETE", { confirmName: "TestPhone" });
    // Also clean up SecondPhone
    await call(side, `/api/android/avds/${avd2[side]}`, "DELETE", { confirmName: "SecondPhone" });
  }
  check("POST /avds/:id/wipe rejects wrong confirmName with 400 on both",
    badWipe.ts.status === 400 && badWipe.rs.status === 400 && JSON.stringify(badWipe.ts.body) === JSON.stringify(badWipe.rs.body), badWipe);
  check("POST /avds/:id/wipe wipes allowlist and frees 6 bytes on both",
    okWipe.ts.status === 200 && okWipe.rs.status === 200 && okWipe.ts.body?.data?.freedBytes === 6
      && JSON.stringify(okWipe.ts.body) === JSON.stringify(okWipe.rs.body),
    okWipe);
  check("DELETE /avds/:id rejects wrong confirmName with 400 on both",
    badDel.ts.status === 400 && badDel.rs.status === 400 && JSON.stringify(badDel.ts.body) === JSON.stringify(badDel.rs.body), badDel);
  check("DELETE /avds/:id removes AVD cleanly on both",
    okDel.ts.status === 200 && okDel.rs.status === 200 && okDel.ts.body?.data?.deleted === "TestPhone"
      && JSON.stringify(okDel.ts.body) === JSON.stringify(okDel.rs.body),
    okDel);
}

console.log(`SUMMARY p10-android (enabled): ${pass} pass, ${fail} fail`);
if (fail > 0) process.exit(1);
