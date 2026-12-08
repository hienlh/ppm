/**
 * The e2e's stand-in for the console host and for PPM, both on loopback (a secure context, so
 * WebAuthn and WebCodecs work without certificates):
 *
 * - `http://localhost:<PORT>`: the service. `/` and `/embed` serve the built viewer page
 *   (`CONSOLE_HOST_UI_DIR`), `/ws` is the direct door (JPEG pictures), `/ws/console-host-relay`
 *   the relay door (H.264 pictures), `/relay/` the relay stand-in page, and `/mock/*` lets the
 *   test change the console's surface and read what the service received.
 * - `http://localhost:<TUNNEL_PORT>`: the tunnel door, as the owner's Cloudflare hostname would
 *   reach it: the same page with the service's `ppm-console-door` meta tag, and `/ws` there is the
 *   tunnel door (user rights unless `TUNNEL_FULL=1`).
 * - `http://127.0.0.1:<PARENT_PORT>/parent.html`: a different origin playing PPM's page, which
 *   embeds `/embed` the way PPM's container does and records what the frame sends it.
 *
 * Pictures come from `PICTURES_DIR`: `frame-*.jpg`, and `stream.h264` (Annex-B, one access unit
 * delimiter per picture).
 */
import { readdirSync, readFileSync, existsSync } from "node:fs";
import { join, extname } from "node:path";
import { MockConsoleHost, type MockPicture } from "./mock-console-host";
import type { Path, SurfaceKind } from "../../../../src/web/remote-viewer/transport/sealed-channel-format";

const PORT = Number(process.env.PORT ?? 5480);
const PARENT_PORT = Number(process.env.PARENT_PORT ?? 5481);
const TUNNEL_PORT = Number(process.env.TUNNEL_PORT ?? 5482);
const TUNNEL_ORIGIN = `http://localhost:${TUNNEL_PORT}`;
const UI_DIR = process.env.CONSOLE_HOST_UI_DIR!;
const RELAY_DIR = process.env.RELAY_PAGE_DIR!;
const PICS = process.env.PICTURES_DIR!;
const ORIGIN = `http://localhost:${PORT}`;
const CODES = { direct: "7K3M-9QXR-2ABP", relay: "4D8R-1ZXW-9HTN", tunnel: "6PW2-HV8C-3MKA" } as const;

function jpegPictures(): MockPicture[] {
  return readdirSync(PICS).filter((n) => n.endsWith(".jpg")).sort()
    .map((n) => ({ codec: "jpeg" as const, key: true, data: new Uint8Array(readFileSync(join(PICS, n))) }));
}

/** Splits an Annex-B stream at its access unit delimiters (NAL type 9). */
function h264Pictures(): MockPicture[] {
  const s = new Uint8Array(readFileSync(join(PICS, "stream.h264")));
  const cuts: number[] = [];
  for (let i = 0; i + 4 < s.length; i++) {
    if (s[i] === 0 && s[i + 1] === 0 && s[i + 2] === 0 && s[i + 3] === 1 && (s[i + 4]! & 0x1f) === 9) cuts.push(i);
  }
  const aus = cuts.map((at, k) => s.subarray(at, k + 1 < cuts.length ? cuts[k + 1] : s.length));
  return aus.map((au) => {
    let key = false;
    for (let i = 0; i + 4 < au.length; i++) if (au[i] === 0 && au[i + 1] === 0 && au[i + 2] === 1 && (au[i + 3]! & 0x1f) === 5) key = true;
    return { codec: "h264" as const, key, data: new Uint8Array(au) };
  });
}

const common = {
  directRpId: "localhost", directOrigin: ORIGIN, tunnelRpId: "localhost", tunnelOrigin: TUNNEL_ORIGIN,
  tunnelFull: process.env.TUNNEL_FULL === "1", enrollCodes: CODES, width: 960, height: 540, fps: 10,
};
const hosts: Record<Path, MockConsoleHost> = {
  direct: await new MockConsoleHost({ ...common, pictures: jpegPictures() }).init(),
  relay: await new MockConsoleHost({ ...common, pictures: h264Pictures() }).init(),
  tunnel: await new MockConsoleHost({ ...common, pictures: jpegPictures() }).init(),
};

const TYPES: Record<string, string> = { ".html": "text/html; charset=utf-8", ".js": "text/javascript", ".css": "text/css", ".json": "application/json" };
function file(dir: string, rel: string, csp?: string): Response {
  const p = join(dir, rel);
  if (!rel || rel.includes("..") || !existsSync(p)) return new Response("not found", { status: 404 });
  const headers: Record<string, string> = { "content-type": TYPES[extname(p)] ?? "application/octet-stream", "cache-control": "no-store" };
  if (csp) headers["content-security-policy"] = csp;
  return new Response(readFileSync(p), { headers });
}

/** The policy the service will send with its page; the e2e proves the page runs under it. */
const SERVICE_CSP = "default-src 'self'; connect-src 'self'; img-src 'self' blob: data:; style-src 'self' 'unsafe-inline'; media-src 'self' blob:; worker-src 'self' blob:; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors http://127.0.0.1:* https:";

type WsData = { path: Path; conn?: { receive: (d: Uint8Array<ArrayBuffer>) => void; dropped: () => void } };

const websocket = {
  open(ws: Bun.ServerWebSocket<WsData>) {
    ws.data.conn = hosts[ws.data.path].accept({ send: (d) => ws.send(d), close: () => ws.close() }, ws.data.path);
  },
  message(ws: Bun.ServerWebSocket<WsData>, msg: string | Buffer) {
    if (typeof msg === "string") { ws.close(); return; }
    ws.data.conn?.receive(new Uint8Array(msg));
  },
  close(ws: Bun.ServerWebSocket<WsData>) { ws.data.conn?.dropped(); },
};

/** The page as the service serves it on its tunnel door: the door named in a meta tag. */
function tunnelPage(): Response {
  const html = readFileSync(join(UI_DIR, "index.html"), "utf-8")
    .replace("<head>", '<head>\n    <meta name="ppm-console-door" content="tunnel" />');
  return new Response(html, { headers: { "content-type": TYPES[".html"]!, "cache-control": "no-store", "content-security-policy": SERVICE_CSP } });
}

Bun.serve<WsData>({
  port: TUNNEL_PORT,
  hostname: "0.0.0.0",
  fetch(req, server) {
    const url = new URL(req.url);
    if (url.pathname === "/ws") return server.upgrade(req, { data: { path: "tunnel" } }) ? undefined : new Response("upgrade failed", { status: 400 });
    if (url.pathname === "/" || url.pathname === "/embed") return tunnelPage();
    return file(UI_DIR, url.pathname.slice(1), SERVICE_CSP);
  },
  websocket,
});

Bun.serve<WsData>({
  port: PORT,
  hostname: "0.0.0.0",
  fetch(req, server) {
    const url = new URL(req.url);
    if (url.pathname === "/ws" || url.pathname === "/ws/console-host-relay") {
      const path: Path = url.pathname === "/ws" ? "direct" : "relay";
      return server.upgrade(req, { data: { path } }) ? undefined : new Response("upgrade failed", { status: 400 });
    }
    if (url.pathname === "/mock/surface" && req.method === "POST") {
      const path = (url.searchParams.get("path") ?? "direct") as Path;
      hosts[path].setSurface((url.searchParams.get("kind") ?? "desktop") as SurfaceKind);
      return Response.json({ ok: true });
    }
    if (url.pathname === "/mock/bye" && req.method === "POST") {
      hosts[(url.searchParams.get("path") ?? "direct") as Path].byeAll(url.searchParams.get("reason") ?? "closed");
      return Response.json({ ok: true });
    }
    if (url.pathname === "/mock/console" && req.method === "POST") {
      const host = hosts.relay;
      host.console = (url.searchParams.get("state") ?? "present") as typeof host.console;
      host.reclaimFails = url.searchParams.get("fail") === "1";
      return Response.json({ ok: true });
    }
    if (url.pathname === "/mock/events") {
      return Response.json(hosts[(url.searchParams.get("path") ?? "direct") as Path].events);
    }
    if (url.pathname === "/" || url.pathname === "/embed") return file(UI_DIR, "index.html", SERVICE_CSP);
    if (url.pathname.startsWith("/relay/")) return file(RELAY_DIR, url.pathname.slice("/relay/".length) || "index.html");
    return file(UI_DIR, url.pathname.slice(1), SERVICE_CSP);
  },
  websocket,
});

const PARENT_HTML = `<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>PPM (test parent)</title><style>html,body{margin:0;height:100%;background:#222;color:#eee;font:13px system-ui}
#box{position:relative;height:calc(100% - 28px)}iframe{border:0;width:100%;height:100%}
#cover{display:none;position:absolute;inset:0;background:rgba(255,0,0,.05)}
#badge{display:none;position:fixed;left:0;padding:2px 6px;background:#f59e0b;color:#000;font-size:11px;pointer-events:none}
#chip{display:none;position:absolute;left:50%;top:50%;width:60px;height:24px;margin:-12px 0 0 -30px;background:#2563eb;pointer-events:none}#log{height:28px;line-height:28px;padding:0 8px}</style></head>
<body><div id="log">PPM test parent</div><div id="box">
<iframe id="frame" src="${ORIGIN}/embed" allow="publickey-credentials-get ${ORIGIN}; publickey-credentials-create ${ORIGIN}; clipboard-write; autoplay; keyboard-map"
 sandbox="allow-scripts allow-same-origin allow-downloads allow-popups"></iframe><div id="cover"></div><div id="badge">BETA</div><div id="chip"></div></div>
<script>
window.__ready = 0; window.__files = []; window.__pulls = 0;
const frame = document.getElementById("frame");
addEventListener("message", (e) => {
  if (e.origin !== ${JSON.stringify(ORIGIN)} || e.source !== frame.contentWindow) return;
  const d = e.data || {};
  if (d.type === "ppm-console-host" && d.event === "ready") {
    window.__ready++;
    frame.contentWindow.postMessage({ type: "ppm-console-host", event: "fit", width: frame.clientWidth, height: frame.clientHeight }, ${JSON.stringify(ORIGIN)});
  }
  if (d.type === "ppm-file-drop") window.__files.push(...(d.files || []).map((f) => f.name));
  if (d.type === "ppm-file-pull") window.__pulls++;
});
window.__cover = (on) => { document.getElementById("cover").style.display = on ? "block" : "none"; };
// "over": on the frame's top-left corner; "beside": in the bar above the frame; null: hidden.
window.__badge = (where) => {
  const b = document.getElementById("badge");
  b.style.display = where ? "block" : "none";
  b.style.top = where === "over" ? "32px" : "4px";
};
window.__chip = (on) => { document.getElementById("chip").style.display = on ? "block" : "none"; };
window.__shift = (px) => { document.getElementById("box").style.marginLeft = px + "px"; };
</script></body></html>`;

Bun.serve({
  port: PARENT_PORT,
  hostname: "0.0.0.0",
  fetch: () => new Response(PARENT_HTML, { headers: { "content-type": "text/html; charset=utf-8" } }),
});

console.log(`mock console host on ${ORIGIN}, parent on http://127.0.0.1:${PARENT_PORT}, ${hosts.relay.opts.pictures.length} H.264 pictures, ${hosts.direct.opts.pictures.length} JPEG pictures`);
