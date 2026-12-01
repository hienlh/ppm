// Paired contract fixture for P10 Remote Desktop family (12 HTTP routes + /ws/remote-desktop).
// Exercises enabled (pass 1), disabled REMOTE_DESKTOP_ENABLED=0 (pass 2), and revoked auth (pass 3)
// with disposable fake ffmpeg, fake mediamtx loopback WHEP relay, and fake xclip — never touches
// the real desktop, real X11/Wayland/uinput, or downloads real binaries.
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

if (process.env.RD_DISABLE_SCRATCH_AUTH === "1") {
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
const DISABLED_PHASE = process.env.RD_DISABLED_PHASE === "1";
const NO_AUTH_PHASE = process.env.RD_NO_AUTH_PHASE === "1";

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
  const ct = (res.headers.get("content-type") || "").split(";")[0];
  const text = await res.text();
  let body = text;
  if (ct === "application/json") {
    try { body = JSON.parse(text); } catch {}
  }
  return { status: res.status, ct, headers: Object.fromEntries(res.headers.entries()), body };
}

async function compare(label, path, method = "GET", body = undefined, opts = {}) {
  const [ts, rs] = await Promise.all([
    call("ts", path, method, body, opts),
    call("rs", path, method, body, opts),
  ]);
  const norm = opts.normalize || ((r) => ({ status: r.status, body: r.body }));
  const nts = norm(ts, "ts");
  const nrs = norm(rs, "rs");
  const same = JSON.stringify(nts) === JSON.stringify(nrs);
  check(`${method} ${path} ${label} -> ${ts.status}`, same, { ts: nts, rs: nrs });
  return [ts, rs];
}

async function wsUpgradeStatus(side, path) {
  const res = await fetch(`${BASES[side]}${path}`, {
    headers: {
      Connection: "Upgrade",
      Upgrade: "websocket",
      "Sec-WebSocket-Version": "13",
      "Sec-WebSocket-Key": "dGhlIHNhbXBsZSBub25jZQ==",
    },
  });
  return res.status;
}

function openWs(side, path) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(`${WS_BASES[side]}${path}`);
    ws.binaryType = "arraybuffer";
    const msgs = [];
    const bins = [];
    let closed = null;
    const waiters = [];
    const wake = () => {
      for (let i = waiters.length - 1; i >= 0; i--) {
        if (waiters[i].check()) {
          const w = waiters.splice(i, 1)[0];
          clearTimeout(w.timer);
          w.resolve(true);
        }
      }
    };
    ws.addEventListener("message", (ev) => {
      if (typeof ev.data === "string") {
        try { msgs.push(JSON.parse(ev.data)); } catch { msgs.push(ev.data); }
      } else {
        bins.push(new Uint8Array(ev.data));
      }
      wake();
    });
    ws.addEventListener("close", (ev) => {
      closed = { code: ev.code, reason: ev.reason };
      wake();
    });
    ws.addEventListener("open", () => {
      resolve({
        ws,
        msgs,
        bins,
        get closed() { return closed; },
        send(v) { ws.send(typeof v === "string" ? v : JSON.stringify(v)); },
        close() { try { ws.close(); } catch {} },
        waitFor(pred, ms = 5000) {
          if (pred()) return Promise.resolve(true);
          return new Promise((res) => {
            const timer = setTimeout(() => {
              const idx = waiters.indexOf(entry);
              if (idx >= 0) waiters.splice(idx, 1);
              res(false);
            }, ms);
            const entry = { check: pred, resolve: res, timer };
            waiters.push(entry);
          });
        },
        waitClose(ms = 3000) {
          if (closed) return Promise.resolve(closed);
          return new Promise((res) => {
            const timer = setTimeout(() => res(closed), ms);
            const entry = { check: () => closed !== null, resolve: () => res(closed), timer };
            waiters.push(entry);
          });
        },
      });
    });
    ws.addEventListener("error", () => reject(new Error(`WS error ${side} ${path}`)));
  });
}

// ===========================================================================
// PASS 2: REMOTE_DESKTOP_ENABLED=0
// ===========================================================================
if (DISABLED_PHASE) {
  await compare("disabled /capabilities -> 404", "/api/remote-desktop/capabilities");
  await compare("disabled /requirements/ffmpeg/install -> 404", "/api/remote-desktop/requirements/ffmpeg/install");
  await compare("disabled /headless-helper -> 404", "/api/remote-desktop/headless-helper");
  await compare("disabled /headless-helper/rescue -> 404", "/api/remote-desktop/headless-helper/rescue");
  await compare("disabled /session -> 404", "/api/remote-desktop/session", "POST", {});
  await compare("disabled /whep/x -> 404", "/api/remote-desktop/whep/x", "POST", {});
  await compare("disabled /relay -> 404", "/api/remote-desktop/relay");

  const wsTs = await wsUpgradeStatus("ts", `/ws/remote-desktop?token=${TOKENS.ts}`);
  const wsRs = await wsUpgradeStatus("rs", `/ws/remote-desktop?token=${TOKENS.rs}`);
  check("ws /ws/remote-desktop disabled returns 404 (TS==Rust)", wsTs === 404 && wsRs === 404, { ts: wsTs, rs: wsRs });

  console.log(`SUMMARY p10-remote-desktop (disabled): ${pass} pass, ${fail} fail`);
  process.exit(fail > 0 ? 1 : 0);
}

// ===========================================================================
// PASS 3: auth.enabled = false (revoked access)
// ===========================================================================
if (NO_AUTH_PHASE) {
  const [capTs, capRs] = await Promise.all([
    call("ts", "/api/remote-desktop/capabilities"),
    call("rs", "/api/remote-desktop/capabilities"),
  ]);
  check("no-auth GET /capabilities reports authRequired=false on both",
    capTs.status === 200 && capRs.status === 200
      && capTs.body?.data?.authRequired === false && capRs.body?.data?.authRequired === false,
    { ts: capTs.body?.data?.authRequired, rs: capRs.body?.data?.authRequired });

  await compare("no-auth POST /session -> 403", "/api/remote-desktop/session", "POST", {});
  await compare("no-auth GET /relay -> 403", "/api/remote-desktop/relay");
  await compare("no-auth POST /whep/x -> 403", "/api/remote-desktop/whep/x", "POST", {});
  await compare("no-auth GET /headless-helper -> 403", "/api/remote-desktop/headless-helper");

  const wsTs = await wsUpgradeStatus("ts", "/ws/remote-desktop");
  const wsRs = await wsUpgradeStatus("rs", "/ws/remote-desktop");
  check("revoked auth refuses /ws/remote-desktop upgrade with 403 on both",
    wsTs === 403 && wsRs === 403, { ts: wsTs, rs: wsRs });

  console.log(`SUMMARY p10-remote-desktop (no-auth): ${pass} pass, ${fail} fail`);
  process.exit(fail > 0 ? 1 : 0);
}

// ===========================================================================
// PASS 1: Enabled (default) with synthetic X11 DISPLAY=:99 + fake ffmpeg + fake mediamtx + fake xclip
// ===========================================================================

// 1. All 12 routes require auth -> 401
for (const [m, p] of [
  ["GET", "/api/remote-desktop/capabilities"],
  ["GET", "/api/remote-desktop/requirements/ffmpeg/install"],
  ["POST", "/api/remote-desktop/requirements/ffmpeg/install"],
  ["POST", "/api/remote-desktop/requirements/win-session/reattach"],
  ["GET", "/api/remote-desktop/headless-helper"],
  ["GET", "/api/remote-desktop/headless-helper/rescue"],
  ["POST", "/api/remote-desktop/headless-helper/confirm"],
  ["POST", "/api/remote-desktop/session"],
  ["POST", "/api/remote-desktop/whep/t1"],
  ["GET", "/api/remote-desktop/relay"],
  ["POST", "/api/remote-desktop/relay/install"],
  ["POST", "/api/remote-desktop/relay/uninstall"],
]) {
  const [ts, rs] = await Promise.all([
    rawFetch("ts", p, { method: m, auth: false }),
    rawFetch("rs", p, { method: m, auth: false }),
  ]);
  check(`unauth ${m} ${p} -> 401`, ts.status === 401 && rs.status === 401, { ts: ts.status, rs: rs.status });
}

// Wrong methods
for (const m of ["POST", "PUT", "PATCH", "DELETE"]) {
  await compare(`wrong method ${m} /capabilities`, "/api/remote-desktop/capabilities", m, {});
}
await compare("wrong method GET /session falls through to app shell", "/api/remote-desktop/session", "GET", undefined, {
  normalize: (r) => ({ status: r.status, isHtml: typeof r.body === "string" && r.body.includes("<!doctype html") }),
});

// WS without token -> 401
{
  const ts = await wsUpgradeStatus("ts", "/ws/remote-desktop");
  const rs = await wsUpgradeStatus("rs", "/ws/remote-desktop");
  check("ws /ws/remote-desktop without token returns 401 (TS==Rust)", ts === 401 && rs === 401, { ts, rs });
}

// 2. Capabilities parity under synthetic X11 DISPLAY=:99 + fake ffmpeg + fake xclip
await compare("enabled capabilities with fake ffmpeg & xclip", "/api/remote-desktop/capabilities");

// Cross-origin rejection -> 403
for (const [m, p] of [
  ["POST", "/api/remote-desktop/session"],
  ["GET", "/api/remote-desktop/relay"],
  ["POST", "/api/remote-desktop/whep/t1"],
]) {
  const [ts, rs] = await Promise.all([
    rawFetch("ts", p, { method: m, headers: { Origin: "https://evil.example" } }),
    rawFetch("rs", p, { method: m, headers: { Origin: "https://evil.example" } }),
  ]);
  check(`cross-origin ${m} ${p} -> 403 on both`,
    ts.status === 403 && rs.status === 403 && JSON.stringify(ts.body) === JSON.stringify(rs.body),
    { ts, rs });
}

// 3. FFmpeg installer + Requirements host actions + Headless helper routes
await compare("GET /requirements/ffmpeg/install idle", "/api/remote-desktop/requirements/ffmpeg/install");
await compare("POST /requirements/ffmpeg/install non-win32 -> 400", "/api/remote-desktop/requirements/ffmpeg/install", "POST", {});
await compare("POST /requirements/x/bogus unknown action -> 404", "/api/remote-desktop/requirements/x/bogus", "POST", {});
await compare("POST /requirements/ffmpeg/request no host action -> 404", "/api/remote-desktop/requirements/ffmpeg/request", "POST", {});
await compare("POST /requirements/win-session/reattach on linux", "/api/remote-desktop/requirements/win-session/reattach", "POST", {});
await compare("POST /requirements/win-display/display-on on linux", "/api/remote-desktop/requirements/win-display/display-on", "POST", {});
await compare("POST /requirements/screen-recording/open-settings", "/api/remote-desktop/requirements/screen-recording/open-settings", "POST", {});

await compare("GET /headless-helper on linux", "/api/remote-desktop/headless-helper");
await compare("GET /headless-helper/rescue on linux", "/api/remote-desktop/headless-helper/rescue");
await compare("POST /headless-helper/confirm on linux", "/api/remote-desktop/headless-helper/confirm", "POST", {});
await compare("POST /headless-helper/install on linux -> 400", "/api/remote-desktop/headless-helper/install", "POST", {});
await compare("POST /headless-helper/uninstall on linux -> 400", "/api/remote-desktop/headless-helper/uninstall", "POST", {});
await compare("POST /headless-helper/bogus -> 404", "/api/remote-desktop/headless-helper/bogus", "POST", {});

// 4. Relay status & bundled vs system uninstall
await compare("GET /relay sees fake system mediamtx on PATH", "/api/remote-desktop/relay");
await compare("POST /relay/uninstall refuses system copy with 409", "/api/remote-desktop/relay/uninstall", "POST", {});

// Plant a disposable bundled copy in both scratch homes, verify GET /relay sees bundled, then uninstall cleanly!
{
  const stBundled = {};
  const unBundled = {};
  for (const side of ["ts", "rs"]) {
    const binDir = join(HOMES[side], "mediamtx", "bin");
    mkdirSync(binDir, { recursive: true });
    const binPath = join(binDir, "mediamtx");
    writeFileSync(binPath, "#!/bin/sh\necho v1.21.1-bundled\n");
    chmodSync(binPath, 0o755);
    stBundled[side] = await call(side, "/api/remote-desktop/relay");
    unBundled[side] = await call(side, "/api/remote-desktop/relay/uninstall", "POST", {});
  }
  check("GET /relay detects bundled copy and POST /relay/uninstall removes it on both",
    stBundled.ts.body?.data?.source === "bundled" && stBundled.rs.body?.data?.source === "bundled"
      && unBundled.ts.status === 200 && unBundled.rs.status === 200
      && unBundled.ts.body?.data?.removed === true && unBundled.rs.body?.data?.removed === true
      && !existsSync(join(HOMES.ts, "mediamtx")) && !existsSync(join(HOMES.rs, "mediamtx")),
    { stBundled, unBundled });
}

// 5. Session nonce minting + /ws/remote-desktop WS video path
const s1 = {};
for (const side of ["ts", "rs"]) {
  s1[side] = await call(side, "/api/remote-desktop/session", "POST", {});
}
check("POST /session mints nonce + wsPath on both",
  s1.ts.status === 200 && s1.rs.status === 200
    && typeof s1.ts.body?.data?.nonce === "string" && typeof s1.rs.body?.data?.nonce === "string"
    && s1.ts.body.data.wsPath === "/ws/remote-desktop" && s1.rs.body.data.wsPath === "/ws/remote-desktop",
  s1);

// Non-JSON first message -> 1008; bad/stale nonce -> 1008
{
  const nonJson = {};
  const badNonce = {};
  for (const side of ["ts", "rs"]) {
    const c1 = await openWs(side, `/ws/remote-desktop?token=${TOKENS[side]}`);
    c1.send("not-json");
    nonJson[side] = await c1.waitClose();
    const c2 = await openWs(side, `/ws/remote-desktop?token=${TOKENS[side]}`);
    c2.send({ type: "auth", nonce: "stale-or-bogus-nonce" });
    badNonce[side] = await c2.waitClose();
  }
  check("ws non-JSON first message closes with 1008 on both",
    nonJson.ts?.code === 1008 && nonJson.rs?.code === 1008 && nonJson.ts.reason === nonJson.rs.reason, nonJson);
  check("ws bad/stale nonce closes with 1008 on both",
    badNonce.ts?.code === 1008 && badNonce.rs?.code === 1008 && badNonce.ts.reason === badNonce.rs.reason, badNonce);
}

// Valid WS auth -> config(avc1.42c01f) + binary 1-byte keyframe (0x01 + Annex-B)
const v1 = {};
for (const side of ["ts", "rs"]) {
  v1[side] = await openWs(side, `/ws/remote-desktop?token=${TOKENS[side]}`);
  v1[side].send({ type: "auth", nonce: s1[side].body.data.nonce });
  const ok = await v1[side].waitFor(() =>
    v1[side].msgs.some((m) => m.type === "config" && m.codec === "avc1.42c01f" && m.preset === "balanced")
      && v1[side].bins.some((b) => b.length > 5 && b[0] === 1),
  );
  check(`v1 received config(avc1.42c01f) + framed keyframe on ${side}`, ok, {
    msgs: v1[side].msgs,
    binCount: v1[side].bins.length,
    firstHdr: v1[side].bins[0]?.[0],
  });
}

// Replayed nonce -> 1008 (consume-once)
{
  const rep = {};
  for (const side of ["ts", "rs"]) {
    const c = await openWs(side, `/ws/remote-desktop?token=${TOKENS[side]}`);
    c.send({ type: "auth", nonce: s1[side].body.data.nonce });
    rep[side] = await c.waitClose();
  }
  check("ws replayed nonce closes with 1008 (consume-once) on both",
    rep.ts?.code === 1008 && rep.rs?.code === 1008 && rep.ts.reason === rep.rs.reason, rep);
}

// Quality switching (low, custom, back to balanced), codec switch, cursor, clipboard roundtrip, ping
for (const side of ["ts", "rs"]) {
  v1[side].send({ type: "ping" });
  v1[side].send({ type: "quality", preset: "low" });
  const gotLow = await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "quality" && m.preset === "low"));
  check(`quality switch to low acknowledged on ${side}`, gotLow);

  v1[side].send({ type: "quality", preset: "custom", percent: 80, fps: 24 });
  const gotCustom = await v1[side].waitFor(() =>
    v1[side].msgs.some((m) => m.type === "quality" && m.custom?.percent === 80 && m.custom?.fps === 24),
  );
  check(`custom quality (80%, 24fps) acknowledged on ${side}`, gotCustom);

  v1[side].send({ type: "quality", preset: "low" });
  const gotBack = await v1[side].waitFor(() =>
    v1[side].msgs.filter((m) => m.type === "quality" && m.preset === "low" && !m.custom).length >= 2,
  );
  check(`leaving custom back to low acknowledged on ${side}`, gotBack);

  v1[side].send({ type: "codec", encoder: "libx264" });
  const gotCodec = await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "codec" && m.encoder === "libx264"));
  check(`codec switch to libx264 acknowledged on ${side}`, gotCodec);

  const clipClient = `Client→Host 😀 (${side})`;
  v1[side].send({ type: "clipboard", text: clipClient });
  const wroteHost = await v1[side].waitFor(() =>
    existsSync("/scratch/fake-clipboard.txt") && readFileSync("/scratch/fake-clipboard.txt", "utf8") === clipClient,
  );
  check(`clipboard client->host wrote via fake xclip on ${side}`, wroteHost);

  const clipHost = `Host→Client 😀 (${side})`;
  writeFileSync("/scratch/fake-clipboard.txt", clipHost);
  v1[side].send({ type: "clipboardRead" });
  const gotClip = await v1[side].waitFor(() =>
    v1[side].msgs.some((m) => m.type === "clipboard" && m.text === clipHost),
  );
  // Second read with unchanged clipboard must dedupe (no duplicate message).
  const beforeDup = v1[side].msgs.filter((m) => m.type === "clipboard").length;
  v1[side].send({ type: "clipboardRead" });
  await Bun.sleep(150);
  const afterDup = v1[side].msgs.filter((m) => m.type === "clipboard").length;
  check(`clipboard host->client read + dedupe via fake xclip on ${side}`,
    gotClip && afterDup === beforeDup, { gotClip, beforeDup, afterDup });

  v1[side].send({ type: "audio", enabled: true });
  const gotAud = await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "audio" && m.enabled === false));
  check(`audio unavailable cleanly reports enabled=false on ${side}`, gotAud);

  v1[side].send({ type: "key", code: "ControlLeft", down: true });
  v1[side].send({ type: "releaseAll" });
}

// 6. Single-active-session eviction + WebRTC WHEP loopback proxy end-to-end!
await compare("POST /whep/unknown-ticket -> 404", "/api/remote-desktop/whep/unknown-ticket", "POST", {});

for (const side of ["ts", "rs"]) {
  const s2 = await call(side, "/api/remote-desktop/session", "POST", {});
  const v2 = await openWs(side, `/ws/remote-desktop?token=${TOKENS[side]}`);
  v2.send({ type: "auth", nonce: s2.body.data.nonce, webrtc: true });

  const evicted = await v1[side].waitClose(3000);
  check(`new session v2 evicted previous session v1 on ${side}`, evicted !== null, evicted);

  const gotWebrtc = await v2.waitFor(() => v2.msgs.some((m) => m.type === "webrtc" && typeof m.whepPath === "string"));
  const wmsg = v2.msgs.find((m) => m.type === "webrtc");
  const whepPath = wmsg?.whepPath;
  check(`v2 started fake mediamtx relay and announced whepPath on ${side}`,
    gotWebrtc && whepPath?.startsWith("/api/remote-desktop/whep/"), wmsg);

  // Wrong Content-Type -> 415
  const badCt = await rawFetch(side, whepPath, {
    method: "POST",
    headers: { "Content-Type": "text/plain" },
    body: "v=0",
  });
  check(`POST whep non-sdp Content-Type -> 415 on ${side}`,
    badCt.status === 415 && badCt.body?.error === "expected application/sdp", badCt);

  // Oversize SDP (> 64 KiB) -> 413
  const bigSdp = await rawFetch(side, whepPath, {
    method: "POST",
    headers: { "Content-Type": "application/sdp" },
    body: "v=0\r\n" + "a".repeat(65 * 1024),
  });
  check(`POST whep > 64 KiB -> 413 on ${side}`,
    bigSdp.status === 413 && bigSdp.body?.error === "SDP offer too large", bigSdp);

  // Relay 500 rejection -> 502
  const rejSdp = await rawFetch(side, whepPath, {
    method: "POST",
    headers: { "Content-Type": "application/sdp" },
    body: "v=0\r\ns=REJECT_ME\r\n",
  });
  check(`POST whep relay rejection -> 502 on ${side}`,
    rejSdp.status === 502 && rejSdp.body?.error === "relay rejected the offer (500)", rejSdp);

  // Valid SDP offer -> 201 application/sdp, Cache-Control: no-store, NO Location header!
  const okSdp = await rawFetch(side, whepPath, {
    method: "POST",
    headers: { "Content-Type": "application/sdp" },
    body: "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=offer\r\n",
  });
  check(`POST whep valid SDP -> 201 application/sdp without Location leak on ${side}`,
    okSdp.status === 201 && okSdp.ct === "application/sdp"
      && okSdp.headers["cache-control"] === "no-store"
      && !("location" in okSdp.headers)
      && typeof okSdp.body === "string" && okSdp.body.includes("s=fake-whep-answer"),
    okSdp);

  // Uninstall refused while relay is active -> 409
  const unBusy = await call(side, "/api/remote-desktop/relay/uninstall", "POST", {});
  check(`POST /relay/uninstall refused while session uses relay -> 409 on ${side}`,
    unBusy.status === 409 && unBusy.body?.error === "A Remote Desktop session is using the relay; end it first",
    unBusy);

  // Stop session -> ticket immediately invalidated -> 404
  v2.send({ type: "stop" });
  await v2.waitClose(3000);
  await Bun.sleep(100);
  const afterClose = await rawFetch(side, whepPath, {
    method: "POST",
    headers: { "Content-Type": "application/sdp" },
    body: "v=0",
  });
  check(`WHEP ticket revoked immediately on session close -> 404 on ${side}`,
    afterClose.status === 404 && afterClose.body?.error === "unknown or expired WebRTC ticket",
    afterClose);
}

console.log(`SUMMARY p10-remote-desktop (enabled): ${pass} pass, ${fail} fail`);
if (fail > 0) process.exit(1);
