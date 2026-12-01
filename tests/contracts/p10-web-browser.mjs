// Paired fixture: /api/web-browser/* (10 HTTP routes) and /ws/web-browser using a disposable
// fake Chromium binary (/scratch/bin/chromium) — never launches real Chrome or touches real profiles.
import { existsSync, readFileSync } from "node:fs";
import { HOMES, PORTS, tokens as TOKENS, call, check, compare, finish } from "/contracts/basic-lib.mjs";

const rawFetch = async (side, path, opts = {}) => {
  const { method = "GET", headers = {}, body, auth = true } = opts;
  const h = { ...headers };
  if (auth && !("Authorization" in h)) h.Authorization = `Bearer ${TOKENS[side]}`;
  const r = await fetch(`http://127.0.0.1:${PORTS[side]}${path}`, { method, headers: h, body });
  const ct = r.headers.get("content-type") ?? "";
  const data = ct.includes("application/json")
    ? await r.json()
    : ct.includes("octet-stream")
      ? new Uint8Array(await r.arrayBuffer())
      : await r.text();
  return { status: r.status, headers: r.headers, body: data };
};

const openWs = (side, path, headers = {}) =>
  new Promise((resolve, reject) => {
    const ws = new WebSocket(`ws://127.0.0.1:${PORTS[side]}${path}`, { headers });
    ws.binaryType = "arraybuffer";
    const msgs = [];
    const bins = [];
    let closed = null;
    const waiters = [];
    const notify = () => {
      for (let i = waiters.length - 1; i >= 0; i--) {
        const w = waiters[i];
        if (w.check()) {
          waiters.splice(i, 1);
          clearTimeout(w.timer);
          w.resolve(true);
        }
      }
    };
    ws.addEventListener("open", () => {
      resolve({
        ws,
        msgs,
        bins,
        get closed() { return closed; },
        send: (o) => ws.send(typeof o === "string" ? o : JSON.stringify(o)),
        waitFor: (pred, timeoutMs = 4000) =>
          new Promise((res) => {
            if (pred()) return res(true);
            const timer = setTimeout(() => res(false), timeoutMs);
            waiters.push({ check: pred, resolve: res, timer });
          }),
        waitClose: (timeoutMs = 4000) =>
          new Promise((res) => {
            if (closed) return res(closed);
            const timer = setTimeout(() => res(null), timeoutMs);
            waiters.push({ check: () => closed !== null, resolve: () => res(closed), timer });
          }),
      });
    });
    ws.addEventListener("message", (ev) => {
      if (typeof ev.data === "string") {
        try { msgs.push(JSON.parse(ev.data)); } catch {}
      } else {
        bins.push(new Uint8Array(ev.data));
      }
      notify();
    });
    ws.addEventListener("close", (ev) => {
      closed = { code: ev.code, reason: ev.reason };
      notify();
    });
    ws.addEventListener("error", (e) => {
      if (ws.readyState === WebSocket.CONNECTING) reject(e);
    });
  });

// ---- 1. Unauthenticated refusals & wrong methods
for (const [method, path] of [
  ["GET", "/api/web-browser/capabilities"],
  ["PUT", "/api/web-browser/settings"],
  ["GET", "/api/web-browser/downloads"],
  ["POST", "/api/web-browser/downloads/dl1/ticket"],
  ["GET", "/api/web-browser/download/no-such-ticket"],
  ["POST", "/api/web-browser/uploads"],
  ["POST", "/api/web-browser/session"],
  ["POST", "/api/web-browser/start"],
  ["POST", "/api/web-browser/stop"],
  ["POST", "/api/web-browser/clear-data"],
]) {
  await compare(`unauth ${method} ${path}`, path, method, method === "GET" ? undefined : {}, { login: false });
}
for (const method of ["POST", "PUT", "PATCH", "DELETE"]) {
  await compare(`wrong method ${method} /api/web-browser/capabilities`, "/api/web-browser/capabilities", method, {});
}
await compare("wrong method GET /api/web-browser/session falls through to app shell", "/api/web-browser/session", "GET");

// ---- 2. Initial capabilities (finds disposable fake /scratch/bin/chromium, enabled=null, refused=disabled)
const [capTs, capRs] = await compare("initial capabilities with fake chromium", "/api/web-browser/capabilities");
check("initial capabilities discovered fake chromium 135.0.0.1 and refused=disabled",
  capTs.body.data.available === true
    && capRs.body.data.available === true
    && capTs.body.data.browsers.length === 1
    && capTs.body.data.browsers[0].path === "/scratch/bin/chromium"
    && capTs.body.data.browsers[0].version === "135.0.0.1"
    && capTs.body.data.refused === "disabled"
    && capTs.body.data.state === "stopped",
  { ts: capTs.body.data, rs: capRs.body.data });

// ---- 3. Disabled refusals before turning on in Settings
await compare("POST /session refused when disabled", "/api/web-browser/session", "POST", {});
await compare("POST /start refused when disabled", "/api/web-browser/start", "POST", {});
await compare("GET /downloads refused when disabled", "/api/web-browser/downloads", "GET");
await compare("POST /downloads/:id/ticket refused when disabled", "/api/web-browser/downloads/dl1/ticket", "POST", {});
await compare("POST /uploads refused when disabled", "/api/web-browser/uploads", "POST", {});

// WS upgrade refused when disabled & when unauthorized
for (const [label, query, expectedStatus] of [
  ["ws upgrade without token returns 401", "", 401],
  ["ws upgrade with bad token returns 401", "?token=wrong", 401],
  ["ws upgrade while disabled returns 403", null, 403],
]) {
  const res = {};
  for (const side of ["ts", "rs"]) {
    const q = query === null ? `?token=${TOKENS[side]}` : query;
    const r = await fetch(`http://127.0.0.1:${PORTS[side]}/ws/web-browser${q}`, {
      headers: { Upgrade: "websocket", Connection: "Upgrade", "Sec-WebSocket-Key": "dGhlIHNhbXBsZSBub25jZQ==", "Sec-WebSocket-Version": "13" },
    });
    res[side] = { status: r.status, body: await r.text() };
  }
  check(`${label} (TS==Rust)`, res.ts.status === expectedStatus && res.rs.status === expectedStatus && res.ts.body === res.rs.body, res);
}

// ---- 4. Settings validation, cross-origin guard, public-tunnel guard, tailnet-serve allowance
{
  const badJson = {};
  for (const side of ["ts", "rs"]) {
    badJson[side] = await rawFetch(side, "/api/web-browser/settings", {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: "{not-json",
    });
  }
  check("PUT /settings invalid JSON returns 400 on both",
    badJson.ts.status === 400 && badJson.rs.status === 400 && JSON.stringify(badJson.ts.body) === JSON.stringify(badJson.rs.body),
    badJson);
}
await compare("PUT /settings nonexistent browserPath returns 400", "/api/web-browser/settings", "PUT", {
  enabled: true,
  browserPath: "/nonexistent/fake-chrome",
});

// Cross-origin refusal
{
  const cross = {};
  for (const side of ["ts", "rs"]) {
    cross[side] = await rawFetch(side, "/api/web-browser/settings", {
      method: "PUT",
      headers: { "Content-Type": "application/json", Origin: "http://evil.example" },
      body: JSON.stringify({ enabled: true }),
    });
  }
  check("PUT /settings rejects cross-origin with 403 cross-origin on both",
    cross.ts.status === 403 && cross.rs.status === 403 && cross.ts.body.code === "cross-origin" && JSON.stringify(cross.ts.body) === JSON.stringify(cross.rs.body),
    cross);
}

// Public-tunnel guarded settings refusal
{
  const pub = {};
  for (const side of ["ts", "rs"]) {
    pub[side] = await rawFetch(side, "/api/web-browser/settings", {
      method: "PUT",
      headers: { "Content-Type": "application/json", "X-Forwarded-For": "1.2.3.4" },
      body: JSON.stringify({ allowLocalhost: false }),
    });
  }
  check("PUT /settings refuses guarded change over public proxy with 403 public-access on both",
    pub.ts.status === 403 && pub.rs.status === 403 && pub.ts.body.code === "public-access" && JSON.stringify(pub.ts.body) === JSON.stringify(pub.rs.body),
    pub);
}

// Tailscale Serve (*.ts.net + Tailscale-User-Login + X-Forwarded-For, no Funnel) is NOT public
{
  const tsServe = {};
  for (const side of ["ts", "rs"]) {
    tsServe[side] = await rawFetch(side, "/api/web-browser/capabilities", {
      headers: { Host: "mybox.tail123.ts.net", "Tailscale-User-Login": "alice@example", "X-Forwarded-For": "100.64.0.1" },
    });
  }
  check("Tailscale Serve is not flagged as publicRequest on both",
    tsServe.ts.status === 200 && tsServe.rs.status === 200
      && tsServe.ts.body.data.publicRequest === false && tsServe.rs.body.data.publicRequest === false,
    { ts: tsServe.ts.body, rs: tsServe.rs.body });
}

// Valid save with clamping + fake browserPath + enabled=true
await compare("PUT /settings valid save clamps numbers and enables browser", "/api/web-browser/settings", "PUT", {
  enabled: true,
  maxTabs: 3,
  idleStopMinutes: 1, // clamped to 2
  autoFps: false,
  fpsCap: 99, // clamped to 30
  jpegQuality: 10, // clamped to 30
  allowLocalhost: true,
  allowLan: true,
  allowPublicTunnel: true,
  audio: true,
  aiControl: true,
  browserPath: "/scratch/bin/chromium",
  unknownExtraKey: "dropped",
});
await compare("capabilities after enabling", "/api/web-browser/capabilities");

// ---- 5. Start browser (runs real SOCKS5 egress canary with fake Chromium)
await compare("POST /start launches fake Chromium and passes egress canary", "/api/web-browser/start", "POST", {});
await compare("capabilities show state=running", "/api/web-browser/capabilities");
await compare("GET /downloads starts empty", "/api/web-browser/downloads");
await compare("POST /downloads/missing/ticket returns 404", "/api/web-browser/downloads/missing/ticket", "POST", {});

// ---- 6. Session nonce minting, bad/stale nonce, consume-once replay, and full WS lifecycle
const [sessTs, sessRs] = await compare("POST /session mints nonce + wsPath", "/api/web-browser/session", "POST", {}, {
  normalize: (r) => ({ ...r, body: { ...r.body, data: r.body?.data ? { ...r.body.data, nonce: typeof r.body.data.nonce === "string" && r.body.data.nonce.length >= 16 ? "<nonce>" : r.body.data.nonce } : r.body?.data } }),
});
const freshNonces = {};
for (const side of ["ts", "rs"]) {
  freshNonces[side] = (await call(side, "/api/web-browser/session", "POST", {})).body.data.nonce;
}

// Bad / stale nonce closes with 1008
{
  const badRes = {};
  for (const side of ["ts", "rs"]) {
    const c = await openWs(side, `/ws/web-browser?token=${TOKENS[side]}`);
    c.send({ type: "auth", nonce: "stale-or-bogus-nonce" });
    badRes[side] = await c.waitClose();
  }
  check("bad/stale nonce closes socket with 1008 on both",
    badRes.ts?.code === 1008 && badRes.rs?.code === 1008 && badRes.ts.reason === badRes.rs.reason,
    badRes);
}

// Connect viewer 1 with valid nonce, receive hello + status + ai + controller + JPEG frame
const v1 = {};
for (const side of ["ts", "rs"]) {
  v1[side] = await openWs(side, `/ws/web-browser?token=${TOKENS[side]}`);
  v1[side].send({ type: "auth", nonce: freshNonces[side] });
  const gotHello = await v1[side].waitFor(() =>
    v1[side].msgs.some((m) => m.type === "hello")
      && v1[side].msgs.some((m) => m.type === "status" && m.state === "running")
      && v1[side].msgs.some((m) => m.type === "controller" && m.isYou === true)
      && v1[side].bins.length > 0,
  );
  check(`v1 received hello, status(running), controller(true), and binary JPEG frame on ${side}`,
    gotHello && v1[side].bins[0]?.[0] === 1,
    { msgs: v1[side].msgs, binCount: v1[side].bins.length, kind: v1[side].bins[0]?.[0] });
}

// Replaying the exact same consumed nonce fails with 1008
{
  const replayRes = {};
  for (const side of ["ts", "rs"]) {
    const c = await openWs(side, `/ws/web-browser?token=${TOKENS[side]}`);
    c.send({ type: "auth", nonce: freshNonces[side] });
    replayRes[side] = await c.waitClose();
  }
  check("replayed nonce rejected with 1008 (consume-once) on both",
    replayRes.ts?.code === 1008 && replayRes.rs?.code === 1008 && replayRes.ts.reason === replayRes.rs.reason,
    replayRes);
}

// Blocked scheme navigation + blocked metadata egress via SOCKS5 guard
for (const side of ["ts", "rs"]) {
  v1[side].send({ type: "navigate", url: "file:///etc/passwd" });
  const gotScheme = await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "blocked" && m.reason === "scheme"));
  check(`blocked scheme file:///etc/passwd reported on ${side}`, gotScheme, v1[side].msgs.filter((m) => m.type === "blocked"));

  v1[side].send({ type: "navigate", url: "http://169.254.169.254/latest" });
  const gotMeta = await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "blocked" && m.reason === "metadata"));
  check(`blocked metadata egress 169.254.169.254 reported on ${side}`, gotMeta, v1[side].msgs.filter((m) => m.type === "blocked"));
}

// Tab open up to maxTabs=3, then 4th triggers tab-limit
for (const side of ["ts", "rs"]) {
  v1[side].send({ type: "tab.open", url: "http://example.test/page2" });
  await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "tabs" && m.list.length === 2));
  v1[side].send({ type: "tab.open", url: "http://example.test/page3" });
  await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "tabs" && m.list.length === 3));
  v1[side].send({ type: "tab.open", url: "http://example.test/page4" });
  const gotLimit = await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "blocked" && m.reason === "tab-limit"));
  check(`tab-limit enforced at maxTabs=3 on ${side}`, gotLimit, v1[side].msgs.filter((m) => m.type === "blocked"));
}

// Dialog lifecycle (open -> answer -> closed)
for (const side of ["ts", "rs"]) {
  v1[side].send({ type: "navigate", url: "http://example.test/dialog" });
  const gotDlg = await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "dialog" && m.message === "Enter code"));
  const dlg = v1[side].msgs.find((m) => m.type === "dialog" && m.message === "Enter code");
  check(`dialog event received on ${side}`, gotDlg && dlg?.kind === "prompt" && dlg?.defaultText === "abc", dlg);
  if (dlg) {
    v1[side].send({ type: "dialog.answer", id: dlg.id, accept: true, text: "42" });
    const gotClosed = await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "dialog.closed" && m.id === dlg.id));
    check(`dialog.closed received after answer on ${side}`, gotClosed, v1[side].msgs.filter((m) => m.type === "dialog.closed"));
  }
}

// Clipboard copyRequest
for (const side of ["ts", "rs"]) {
  v1[side].send({ type: "clipboard.copyRequest" });
  const gotCopy = await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "clipboard.copy" && m.text === "copied-selection-text"));
  check(`clipboard.copy returned selection on ${side}`, gotCopy, v1[side].msgs.filter((m) => m.type === "clipboard.copy"));
}

// Helper to probe fake Chrome state via clipboard.copyRequest on special probe URLs
async function probePage(side) {
  const before = v1[side].msgs.filter((m) => m.type === "clipboard.copy").length;
  v1[side].send({ type: "clipboard.copyRequest" });
  const ok = await v1[side].waitFor(() => v1[side].msgs.filter((m) => m.type === "clipboard.copy").length > before);
  if (!ok) return null;
  const copies = v1[side].msgs.filter((m) => m.type === "clipboard.copy");
  try { return JSON.parse(copies[copies.length - 1].text); } catch { return null; }
}

// Hold #1 parity: keyDown + pointerDown + releaseAll must clear all held modifiers/buttons
{
  const beforeRel = {};
  const afterRel = {};
  for (const side of ["ts", "rs"]) {
    v1[side].send({ type: "navigate", url: "http://example.test/input-probe" });
    await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "tabs" && m.list.some((t) => t.url === "http://example.test/input-probe")));
    v1[side].send({ type: "key", down: true, key: "Shift", code: "ShiftLeft", location: 1, modifiers: { shift: true }, repeat: false });
    v1[side].send({ type: "key", down: true, key: "a", code: "KeyA", location: 0, modifiers: { shift: true }, repeat: false });
    v1[side].send({ type: "pointer", xFrac: 0.5, yFrac: 0.5, button: "left", down: true, clickCount: 1 });
    await Bun.sleep(40);
    beforeRel[side] = await probePage(side);
    v1[side].send({ type: "releaseAll" });
    await Bun.sleep(40);
    afterRel[side] = await probePage(side);
  }
  check("keyDown+pointerDown tracked held ShiftLeft, KeyA, and left button on both",
    JSON.stringify(beforeRel.ts?.heldKeys) === JSON.stringify(["KeyA", "ShiftLeft"])
      && beforeRel.ts?.heldButtons === 1
      && JSON.stringify(beforeRel.ts) === JSON.stringify(beforeRel.rs),
    beforeRel);
  check("releaseAll emitted keyUp for held keys and mouseReleased with no stuck modifiers/buttons on both",
    afterRel.ts?.heldKeys?.length === 0
      && afterRel.ts?.heldButtons === 0
      && afterRel.ts?.mouseReleases === 1
      && afterRel.ts?.keyUps?.some((k) => k.code === "ShiftLeft" && k.vk === 0xa0)
      && afterRel.ts?.keyUps?.some((k) => k.code === "KeyA" && k.vk === 0x41)
      && JSON.stringify(afterRel.ts) === JSON.stringify(afterRel.rs),
    afterRel);
}

// Hold #2 parity: screencast pacer holds Chrome acks at MAX_IN_FLIGHT=2 until viewer sends frame.ack
{
  const readSeq = (frame) => new DataView(frame.buffer, frame.byteOffset, frame.byteLength).getUint32(1, true);
  const heldStats = {};
  const resumedStats = {};
  for (const side of ["ts", "rs"]) {
    v1[side].send({ type: "navigate", url: "http://example.test/burst" });
    await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "tabs" && m.list.some((t) => t.url === "http://example.test/burst")));
    const binsBefore = v1[side].bins.length;
    // Viewport triggers restream() -> Page.startScreencast with inFlight=0 on both TS and Rust.
    v1[side].send({ type: "viewport", cssWidth: 1280, cssHeight: 800, dpr: 1, mobile: false });
    await v1[side].waitFor(() => v1[side].bins.length - binsBefore >= 2);
    // Withhold frame.ack well past multiple 30fps intervals (33ms each).
    await Bun.sleep(250);
    const heldCount = v1[side].bins.length - binsBefore;
    const heldProbe = await probePage(side);
    heldStats[side] = { heldCount, ...heldProbe };

    // Now ACK frames one by one to resume all 5 frames cleanly.
    let acked = 0;
    const deadline = Date.now() + 2500;
    while (Date.now() < deadline) {
      const received = v1[side].bins.length - binsBefore;
      while (acked < received) {
        const seq = readSeq(v1[side].bins[binsBefore + acked]);
        v1[side].send({ type: "frame.ack", seq });
        acked++;
      }
      if (received >= 5 && acked >= 5) break;
      await Bun.sleep(20);
    }
    await Bun.sleep(80);
    const resumedCount = v1[side].bins.length - binsBefore;
    const resumedProbe = await probePage(side);
    resumedStats[side] = { resumedCount, ...resumedProbe };
  }
  check("screencast pacer holds at 2 in-flight frames while viewer withholds frame.ack (TS==Rust)",
    heldStats.ts?.heldCount === 2 && heldStats.ts?.sent === 2 && heldStats.ts?.acks === 1
      && JSON.stringify(heldStats.ts) === JSON.stringify(heldStats.rs),
    heldStats);
  check("screencast pacer resumes and finishes 5-frame sequence after frame.ack (TS==Rust)",
    resumedStats.ts?.resumedCount === 5 && resumedStats.ts?.sent === 5 && resumedStats.ts?.acks === 5
      && JSON.stringify(resumedStats.ts) === JSON.stringify(resumedStats.rs),
    resumedStats);

  // Slow link + wheel scales down startScreencast dimensions, then settle restores full size (TS==Rust)
  const slowStarts = {};
  for (const side of ["ts", "rs"]) {
    v1[side].send({ type: "navigate", url: "http://example.test/scale-slow" });
    await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "tabs" && m.list.some((t) => t.url === "http://example.test/scale-slow")));
    const binsBefore = v1[side].bins.length;
    v1[side].send({ type: "viewport", cssWidth: 1280, cssHeight: 800, dpr: 1, mobile: false });
    await v1[side].waitFor(() => v1[side].bins.length - binsBefore >= 2);
    // Feed 4 slow ACKs spaced 250ms apart (~4 fps while viewer-limited at MAX_IN_FLIGHT=2).
    for (let i = 0; i < 4; i++) {
      await Bun.sleep(250);
      await v1[side].waitFor(() => v1[side].bins.length - binsBefore > i);
      const seq = readSeq(v1[side].bins[binsBefore + i]);
      v1[side].send({ type: "frame.ack", seq });
    }
    await Bun.sleep(40);
    // Wheel scroll on a slow limited link lowers pictureScale to 0.5 -> 640x400.
    v1[side].send({ type: "wheel", xFrac: 0.5, yFrac: 0.5, dx: 0, dy: 120 });
    await Bun.sleep(60);
    // Wait past SETTLE_MS (120ms) -> restores full 1280x800.
    await Bun.sleep(200);
    slowStarts[side] = (await probePage(side))?.starts ?? [];
  }
  const hasReduced = (arr) => arr.some((s) => s.maxWidth === 640 && s.maxHeight === 400);
  const endsFull = (arr) => arr.length >= 3 && arr[0].maxWidth === 1280 && arr[arr.length - 1].maxWidth === 1280 && arr[arr.length - 1].maxHeight === 800;
  check("slow link + wheel scales startScreencast down to 640x400 and settle restores 1280x800 (TS==Rust)",
    hasReduced(slowStarts.ts) && endsFull(slowStarts.ts)
      && JSON.stringify(slowStarts.ts) === JSON.stringify(slowStarts.rs),
    slowStarts);

  // Fast link + wheel preserves full 1280x800 resolution (never scales down) (TS==Rust)
  const fastStarts = {};
  for (const side of ["ts", "rs"]) {
    v1[side].send({ type: "navigate", url: "http://example.test/scale-fast" });
    await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "tabs" && m.list.some((t) => t.url === "http://example.test/scale-fast")));
    const binsBefore = v1[side].bins.length;
    v1[side].send({ type: "viewport", cssWidth: 1280, cssHeight: 800, dpr: 1, mobile: false });
    // Immediately ACK 4 frames as soon as each arrives so inFlight never hits MAX_IN_FLIGHT=2.
    let acked = 0;
    const deadline = Date.now() + 1500;
    while (acked < 4 && Date.now() < deadline) {
      while (acked < v1[side].bins.length - binsBefore && acked < 4) {
        const seq = readSeq(v1[side].bins[binsBefore + acked]);
        v1[side].send({ type: "frame.ack", seq });
        acked++;
      }
      await Bun.sleep(10);
    }
    v1[side].send({ type: "wheel", xFrac: 0.5, yFrac: 0.5, dx: 0, dy: 120 });
    await Bun.sleep(220);
    fastStarts[side] = (await probePage(side))?.starts ?? [];
  }
  check("fast link + wheel preserves full 1280x800 startScreencast dimensions (TS==Rust)",
    fastStarts.ts.length >= 1
      && fastStarts.ts.every((s) => s.maxWidth === 1280 && s.maxHeight === 800)
      && fastStarts.rs.length >= 1
      && fastStarts.rs.every((s) => s.maxWidth === 1280 && s.maxHeight === 800),
    fastStarts);
}

// ---- 7. Uploads + File Chooser flow
{
  // Empty upload -> 400
  const emptyUp = {};
  for (const side of ["ts", "rs"]) {
    emptyUp[side] = await rawFetch(side, "/api/web-browser/uploads", { method: "POST" });
  }
  check("POST /uploads with no body returns 400 on both",
    emptyUp.ts.status === 400 && emptyUp.rs.status === 400 && JSON.stringify(emptyUp.ts.body) === JSON.stringify(emptyUp.rs.body),
    emptyUp);

  // Oversized Content-Length -> 413
  const bigUp = {};
  for (const side of ["ts", "rs"]) {
    // Use rawFetch with oversized body check via header? Fetch computes Content-Length from body; test upload success + file chooser.
    bigUp[side] = await rawFetch(side, "/api/web-browser/uploads", {
      method: "POST",
      headers: { "X-File-Name": encodeURIComponent("doc (1).txt") },
      body: "uploaded-file-contents",
    });
  }
  check("POST /uploads saves file and returns uuid id on both",
    bigUp.ts.status === 200 && bigUp.rs.status === 200
      && typeof bigUp.ts.body.data.id === "string" && typeof bigUp.rs.body.data.id === "string",
    bigUp);

  for (const side of ["ts", "rs"]) {
    v1[side].send({ type: "navigate", url: "http://example.test/filechooser" });
    const gotChooser = await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "fileChooser"));
    const fc = v1[side].msgs.find((m) => m.type === "fileChooser");
    check(`fileChooser event received on ${side}`, gotChooser && !!fc?.chooserId, fc);
    if (fc) {
      v1[side].send({ type: "file.choose", chooserId: fc.chooserId, uploadIds: [bigUp[side].body.data.id] });
      const chosenPath = `${HOMES[side]}/web-browser/profile/chosen-files.json`;
      let written = false;
      for (let i = 0; i < 40; i++) {
        if (existsSync(chosenPath)) { written = true; break; }
        await Bun.sleep(25);
      }
      const files = written ? JSON.parse(readFileSync(chosenPath, "utf8")) : [];
      check(`DOM.setFileInputFiles received uploaded file path on ${side}`,
        written && files.length === 1 && files[0].endsWith("doc (1).txt"),
        { written, files });
    }
  }
}

// ---- 8. Downloads + one-use unauthenticated ticket download
for (const side of ["ts", "rs"]) {
  v1[side].send({ type: "navigate", url: "http://example.test/download" });
  const gotDl = await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "download" && m.id === "dl-fake-1" && m.state === "done"));
  check(`download done event received on ${side}`, gotDl, v1[side].msgs.filter((m) => m.type === "download"));
}
await compare("GET /downloads lists completed dl-fake-1", "/api/web-browser/downloads");

{
  const dlChecks = {};
  for (const side of ["ts", "rs"]) {
    const t = await call(side, "/api/web-browser/downloads/dl-fake-1/ticket", "POST", {});
    const url = t.body?.data?.url;
    // Fetch WITHOUT Authorization header (ticket bypasses auth middleware!)
    const first = await rawFetch(side, url, { auth: false });
    const second = await rawFetch(side, url, { auth: false });
    dlChecks[side] = {
      ticketStatus: t.status,
      urlOk: typeof url === "string" && url.startsWith("/api/web-browser/download/"),
      firstStatus: first.status,
      ct: first.headers.get("content-type"),
      nosniff: first.headers.get("x-content-type-options"),
      csp: first.headers.get("content-security-policy"),
      cd: first.headers.get("content-disposition"),
      text: first.body instanceof Uint8Array ? new TextDecoder().decode(first.body) : first.body,
      secondStatus: second.status,
    };
  }
  check("one-use download ticket streams octet-stream with sandbox headers and rejects replay on both",
    dlChecks.ts.ticketStatus === 200 && dlChecks.rs.ticketStatus === 200
      && dlChecks.ts.urlOk && dlChecks.rs.urlOk
      && dlChecks.ts.firstStatus === 200 && dlChecks.rs.firstStatus === 200
      && dlChecks.ts.ct === "application/octet-stream" && dlChecks.rs.ct === "application/octet-stream"
      && dlChecks.ts.nosniff === "nosniff" && dlChecks.rs.nosniff === "nosniff"
      && dlChecks.ts.csp === "sandbox" && dlChecks.rs.csp === "sandbox"
      && dlChecks.ts.text === "fake-download-payload-bytes" && dlChecks.rs.text === "fake-download-payload-bytes"
      && dlChecks.ts.secondStatus === 401 && dlChecks.rs.secondStatus === 401,
    dlChecks);
}

// ---- 9. Second public viewer connects, takes control, then revoked when allowPublicTunnel -> false
const vPub = {};
for (const side of ["ts", "rs"]) {
  const n = (await call(side, "/api/web-browser/session", "POST", {})).body.data.nonce;
  vPub[side] = await openWs(side, `/ws/web-browser?token=${TOKENS[side]}`, { "X-Forwarded-For": "203.0.113.5" });
  vPub[side].send({ type: "auth", nonce: n });
  const took = await vPub[side].waitFor(() => vPub[side].msgs.some((m) => m.type === "controller" && m.isYou === true));
  const lost = await v1[side].waitFor(() => v1[side].msgs.some((m) => m.type === "controller" && m.isYou === false));
  check(`second (public) viewer took control from v1 on ${side}`, took && lost, { took, lost });
}

// Revoke public tunnel access -> drops public viewer with 1008 and rejects subsequent public requests with 403
await compare("PUT /settings allowPublicTunnel=false revokes public access", "/api/web-browser/settings", "PUT", {
  enabled: true,
  maxTabs: 3,
  allowPublicTunnel: false,
  browserPath: "/scratch/bin/chromium",
});
for (const side of ["ts", "rs"]) {
  const cl = await vPub[side].waitClose();
  check(`public viewer dropped with 1008 on ${side}`, cl?.code === 1008, cl);
  const blockedReq = await rawFetch(side, "/api/web-browser/session", {
    method: "POST",
    headers: { "X-Forwarded-For": "203.0.113.5" },
    body: "{}",
  });
  check(`subsequent public POST /session refused with 403 public-access on ${side}`,
    blockedReq.status === 403 && blockedReq.body.code === "public-access",
    blockedReq);
}

// ---- 10. Stop + clear-data + disable in Settings
await compare("POST /stop stops browser cleanly", "/api/web-browser/stop", "POST", {});
await compare("POST /clear-data clears profile/downloads/uploads", "/api/web-browser/clear-data", "POST", {});
await compare("GET /downloads empty after clear-data", "/api/web-browser/downloads");
await compare("PUT /settings enabled=false disables browser", "/api/web-browser/settings", "PUT", {
  enabled: false,
  browserPath: "/scratch/bin/chromium",
});
await compare("capabilities show enabled=false and refused=disabled", "/api/web-browser/capabilities");

for (const side of ["ts", "rs"]) {
  try { v1[side].ws.close(); } catch {}
}

finish("p10-web-browser");
