/**
 * Isolated real-route server for `tests/e2e/console-host-ppm-e2e.mjs`: PPM's side of the
 * Console Host (status route, Settings, the Remote Desktop box, the relay socket) against a
 * stand-in service. Never use __serve__.
 *
 * The stand-in lives in this process and is switched with `POST /__ch-test/mode`:
 * - `absent`: nothing listens (not installed, or switched off and stopped);
 * - `on-direct`: the control pipe answers with an HTTPS page that says `ready` in a frame;
 * - `on-no-direct`: the control pipe answers, but the service's page is not listening.
 * Its pipes are Unix sockets (or named pipes on Windows) under `PPM_CONSOLE_HOST_TEST_PIPES`,
 * which is what points PPM at it. The relay socket echoes every record back unchanged.
 *
 * Authentication is on with a token chosen by the e2e (`PPM_CH_TEST_TOKEN`), because the relay
 * refuses to exist without it. The HTTPS page uses a throwaway self-signed certificate made
 * with `openssl` for 127.0.0.1; the browser context ignores certificate errors.
 */
import { existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, rmSync } from "node:fs";
import net from "node:net";
import { join, resolve } from "node:path";

const canonical = (path: string) => realpathSync(path).replace(/\\/g, "/").toLowerCase();
const ppmHome = process.env.PPM_HOME, sandboxHome = process.env.HOME;
const profile = process.env.USERPROFILE, realHomePath = process.env.PPM_HTML_TEST_REAL_HOME;
if (!ppmHome || !sandboxHome || !profile || !realHomePath) throw new Error("Fixture requires isolated PPM_HOME, HOME, USERPROFILE and the parent's real home.");
const realHome = canonical(realHomePath), privateHome = canonical(sandboxHome), privatePpm = canonical(ppmHome);
if (privateHome === realHome || canonical(profile) !== privateHome || privatePpm === realHome ||
    privatePpm === `${realHome}/.ppm` || privatePpm.startsWith(`${realHome}/.ppm/`)) {
  throw new Error("Refusing the production home or PPM directory");
}
if (existsSync(resolve(ppmHome, "ppm.db"))) throw new Error("Fixture requires an empty PPM_HOME");
if (process.argv.includes("__serve__") || process.env.PPM_ALLOW_PROD_DB) throw new Error("Production flags are forbidden");
const port = Number(process.env.PPM_HTML_TEST_PORT);
if (!Number.isInteger(port) || port < 1024 || port > 65535 || [3211, 3212, 8080, 8081].includes(port)) throw new Error("Invalid fixture port");
const token = process.env.PPM_CH_TEST_TOKEN;
if (!token || token.length < 16) throw new Error("PPM_CH_TEST_TOKEN required");
for (const key of ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "OPENAI_API_KEY", "CODEX_API_KEY", "CURSOR_API_KEY"]) delete process.env[key];

// The stand-in's pipes, inside the scratch PPM folder (a named pipe name on Windows).
// `PPM_CH_EXTERNAL_PIPES` points PPM at a real service instead (the service's developer mode,
// `console-host-relay-dev-binary-e2e.ts`); the stand-in then never listens.
const externalPipes = process.env.PPM_CH_EXTERNAL_PIPES?.trim();
const pipePrefix = externalPipes
  || (process.platform === "win32" ? String.raw`\\.\pipe\ppm-e2e-console-host-${process.pid}` : join(ppmHome, "ch"));
process.env.PPM_CONSOLE_HOST_TEST_PIPES = pipePrefix;
// The stand-in pipes are honoured only in a test run; this fixture is one.
process.env.NODE_ENV = "test";

// Where a file sent from the viewer lands: the scratch home's Downloads, which every platform's
// known-folder lookup falls back to.
const downloads = join(sandboxHome, "Downloads");
mkdirSync(downloads, { recursive: true });

const { configService } = await import("../../../src/services/config.service");
configService.load();
configService.set("auth", { ...configService.get("auth"), enabled: true, token });
configService.set("host", "127.0.0.1");
configService.set("port", port);
// PPM's own modules are loaded before the feature intros are answered: answering one starts
// listeners (the card desk's among them) that import `ws/global`, and under Bun 1.3 a listener
// reaching it while the server graph is still being evaluated finds it uninitialised.
const { app } = await import("../../../src/server/index");
const { globalWebSocket } = await import("../../../src/server/ws/global");
const { consoleHostRelayUpgradeRefusal, consoleHostRelayWebSocket } = await import("../../../src/server/ws/console-host-relay");
await (await import("./answer-feature-intros")).answerFeatureIntrosAtStartup();

// ---- The service's page over HTTPS (stand-in only) -----------------------------------------
function startEmbed() {
const certDir = join(ppmHome!, "cert");
mkdirSync(certDir, { recursive: true });
const made = Bun.spawnSync(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes",
  "-keyout", join(certDir, "key.pem"), "-out", join(certDir, "cert.pem"), "-days", "1", "-subj", "/CN=127.0.0.1",
  "-addext", "subjectAltName=IP:127.0.0.1"], { stdout: "ignore", stderr: "pipe" });
if (made.exitCode !== 0) throw new Error(`openssl could not make a test certificate: ${made.stderr.toString()}`);

// Stands in for the service's framed viewer: says `ready` to its parent, shows the box size it is
// told, and shows what Chromium's visibility tracking (the signal the real viewer's click guard
// reads) says about the frame: "visible no" while anything of the embedding page covers it.
const EMBED_HTML = `<!doctype html><meta charset="utf-8"><title>Service page</title>
<body style="margin:0;height:100vh;display:grid;place-items:center;background:#0b3d2e;color:#d7ffe9;font:16px system-ui">
<div style="text-align:center"><div style="font-size:20px;font-weight:600">Service page (test stand-in)</div>
<div id="fit">waiting for the box size</div><div id="visible">visible unknown</div></div>
<script>
addEventListener("message", (e) => {
  const d = e.data;
  if (d && d.type === "ppm-console-host" && d.event === "fit") document.getElementById("fit").textContent = "box " + d.width + " x " + d.height;
});
const shown = document.getElementById("visible");
try {
  new IntersectionObserver((entries) => {
    shown.textContent = "visible " + (entries[entries.length - 1].isVisible ? "yes" : "no");
  }, { trackVisibility: true, delay: 100 }).observe(document.body);
} catch { shown.textContent = "visible unsupported"; }
parent.postMessage({ type: "ppm-console-host", event: "ready" }, "*");
</script></body>`;
return Bun.serve({
  port: 0, hostname: "127.0.0.1",
  tls: { cert: Bun.file(join(certDir, "cert.pem")), key: Bun.file(join(certDir, "key.pem")) },
  fetch: (req) => new URL(req.url).pathname === "/embed"
    ? new Response(EMBED_HTML, { headers: { "Content-Type": "text/html; charset=utf-8" } })
    : new Response("Not Found", { status: 404 }),
});
}
const embed = externalPipes ? null : startEmbed();
const directOrigin = embed ? `https://127.0.0.1:${embed.port}` : "https://127.0.0.1:1";

// ---- The stand-in service's pipes ---------------------------------------------------------
type Mode = "absent" | "on-direct" | "on-no-direct";
let mode: Mode = "absent";
// `relaySocketsOpen` / `relaySocketsMax`: browser sockets on /ws/console-host-relay open now and
// at most at once since the last `POST /__ch-test/reset-relay-max` (a second window must never
// hold one while the first still does).
const counts = { off: 0, relayRecords: 0, relayConnections: 0, relaySocketsOpen: 0, relaySocketsMax: 0, relaySocketsOpened: 0 };
let control: net.Server | null = null;
let relay: net.Server | null = null;
// `POST /__ch-test/relay-silent`: the relay pipe takes records and answers nothing, so a viewer
// stays connected waiting for the service (a session held open) instead of failing at once.
let relaySilent = false;

function listen(path: string, onConn: (c: net.Socket) => void): Promise<net.Server> {
  if (process.platform !== "win32" && existsSync(path)) rmSync(path);
  const s = net.createServer(onConn);
  return new Promise((done) => s.listen(path, () => done(s)));
}
function close(s: net.Server | null): Promise<void> {
  return new Promise((done) => (s ? s.close(() => done()) : done()));
}

function controlAnswer(cmd: string): unknown {
  if (cmd === "hello") return { ok: true, coreVersion: "1.0.0-test", uiVersion: "1.0.0-test", protocolVersion: 1, minProtocol: 1, relay: true };
  if (cmd === "status") {
    return {
      ok: true, mode: "test", expiresAt: Date.now() + 6 * 3_600_000, runEndsAt: null,
      direct: { listening: mode === "on-direct", url: directOrigin },
      relay: { enabled: true, pipe: `${pipePrefix}-relay` },
      session: null, lockout: { direct: false, relay: false },
    };
  }
  if (cmd === "off") { counts.off++; return { ok: true }; }
  return { ok: false, error: "unknown command" };
}

async function setMode(next: Mode): Promise<void> {
  await close(control); await close(relay);
  control = relay = null;
  mode = next;
  if (next === "absent") return;
  control = await listen(`${pipePrefix}-control`, (c) => {
    let buf = "";
    c.on("data", (d) => {
      buf += d.toString();
      const nl = buf.indexOf("\n");
      if (nl < 0) return;
      const { cmd } = JSON.parse(buf.slice(0, nl)) as { cmd: string };
      c.end(`${JSON.stringify(controlAnswer(cmd))}\n`);
    });
    c.on("error", () => {});
  });
  // Echoes each record back exactly as it came: the relay must carry it unchanged both ways.
  relay = await listen(`${pipePrefix}-relay`, (c) => {
    counts.relayConnections++;
    let pending = Buffer.alloc(0);
    c.on("data", (d: Buffer) => {
      pending = Buffer.concat([pending, d]);
      while (pending.length >= 4) {
        const len = pending.readUInt32BE(0);
        if (pending.length < 4 + len) break;
        const record = pending.subarray(0, 4 + len);
        pending = pending.subarray(4 + len);
        counts.relayRecords++;
        if (!relaySilent) c.write(Buffer.from(record));
      }
    });
    c.on("error", () => {});
  });
}

// ---- PPM ----------------------------------------------------------------------------------
type SocketData = { type: "health" | "global" | "console-host-relay"; token?: string | null };

const server = Bun.serve<SocketData>({
  port, hostname: "127.0.0.1",
  async fetch(req, instance) {
    const url = new URL(req.url);
    if (url.pathname === "/__html-test/shutdown" && req.method === "POST") {
      setTimeout(shutdown, 50);
      return new Response("Stopping fixture");
    }
    if (url.pathname === "/__ch-test/mode" && req.method === "POST") {
      const { mode: next } = (await req.json()) as { mode: Mode };
      if (!["absent", "on-direct", "on-no-direct"].includes(next)) return new Response("bad mode", { status: 400 });
      if (externalPipes) return new Response("a real service is attached", { status: 409 });
      await setMode(next);
      return Response.json({ mode, directOrigin });
    }
    if (url.pathname === "/__ch-test/counts") return Response.json(counts);
    if (url.pathname === "/__ch-test/relay-silent" && req.method === "POST") {
      relaySilent = ((await req.json()) as { silent?: boolean }).silent === true;
      return Response.json({ relaySilent });
    }
    if (url.pathname === "/__ch-test/reset-relay-max" && req.method === "POST") {
      counts.relaySocketsMax = counts.relaySocketsOpen;
      return Response.json(counts);
    }
    // The relay-through-PPM test page (`fixtures/console-host-relay-page`), when one was built.
    const relayPageDir = process.env.PPM_CH_RELAY_PAGE_DIR;
    if (relayPageDir && (url.pathname === "/relay" || url.pathname.startsWith("/relay/"))) {
      const rel = url.pathname.slice("/relay/".length) || "index.html";
      if (rel.includes("..") || rel.includes("\\")) return new Response("Not Found", { status: 404 });
      const file = Bun.file(join(relayPageDir, rel));
      return (await file.exists()) ? new Response(file) : new Response("Not Found", { status: 404 });
    }
    if (url.pathname === "/__ch-test/downloads") {
      return Response.json(readdirSync(downloads).map((name) => ({ name, text: readFileSync(join(downloads, name), "utf8") })));
    }
    if (url.pathname === "/ws/health") return instance.upgrade(req, { data: { type: "health" } }) ? undefined : new Response("no", { status: 400 });
    if (url.pathname === "/ws/console-host-relay") {
      const refusal = consoleHostRelayUpgradeRefusal(url);
      if (refusal) return refusal;
      return instance.upgrade(req, { data: { type: "console-host-relay" } }) ? undefined : new Response("no", { status: 400 });
    }
    if (url.pathname === "/ws/global") {
      if (url.searchParams.get("token") !== token) return new Response("Unauthorized", { status: 401 });
      return instance.upgrade(req, { data: { type: "global", token } }) ? undefined : new Response("no", { status: 400 });
    }
    if (url.pathname.startsWith("/ws/")) return new Response("Socket disabled in fixture", { status: 404 });
    if (/^\/api\/(?:tunnels?|preview|upgrade|codex-accounts|proxy|mcp|remote-desktop|accounts)(?:\/|$)/.test(url.pathname)) {
      return new Response("Disabled in fixture", { status: 403 });
    }
    return app.fetch(req, instance);
  },
  websocket: {
    idleTimeout: 960, sendPong: true,
    open(ws) {
      if (ws.data.type === "console-host-relay") {
        counts.relaySocketsOpen++;
        counts.relaySocketsOpened++;
        counts.relaySocketsMax = Math.max(counts.relaySocketsMax, counts.relaySocketsOpen);
        consoleHostRelayWebSocket.open(ws as never);
      }
      else if (ws.data.type === "global") globalWebSocket.open(ws as never);
    },
    message(ws, message) {
      if (ws.data.type === "console-host-relay") consoleHostRelayWebSocket.message(ws as never, message as never);
      else if (ws.data.type === "global") globalWebSocket.message(ws as never, message as string);
      else ws.send("pong");
    },
    drain(ws) {
      if (ws.data.type === "console-host-relay") consoleHostRelayWebSocket.drain(ws as never);
    },
    close(ws) {
      if (ws.data.type === "console-host-relay") {
        counts.relaySocketsOpen = Math.max(0, counts.relaySocketsOpen - 1);
        consoleHostRelayWebSocket.close(ws as never);
      } else if (ws.data.type === "global") globalWebSocket.close(ws as never);
    },
  },
});
async function shutdown() {
  await setMode("absent");
  embed?.stop(true);
  server.stop(true);
  process.exit(0);
}
process.on("SIGINT", () => void shutdown());
process.on("SIGTERM", () => void shutdown());
console.log(`Console Host fixture ready at http://127.0.0.1:${server.port}; stand-in service page at ${directOrigin}.`);
