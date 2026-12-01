import assert from "node:assert/strict";
assert.equal(process.env.HOME, "/scratch/home");
import net from "node:net";
import http from "node:http";
import { existsSync, readFileSync } from "node:fs";

const STATE_FILE = "/scratch/cf-api-state.json";

function readState() {
  if (!existsSync(STATE_FILE)) return {};
  try { return JSON.parse(readFileSync(STATE_FILE, "utf8")); } catch { return {}; }
}

const proxy = http.createServer();
proxy.on("connect", (req, socket, head) => {
  if (req.url !== "api.cloudflare.com:443") {
    socket.destroy();
    return;
  }
  const upstream = net.connect(18447, "127.0.0.1", () => {
    socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
    if (head.length) upstream.write(head);
    upstream.pipe(socket).pipe(upstream);
  });
  upstream.on("error", () => socket.destroy());
  socket.on("error", () => upstream.destroy());
});
proxy.listen(18448, "127.0.0.1");

Bun.serve({
  hostname: "127.0.0.1",
  port: 18447,
  tls: {
    key: Bun.file("/scratch/peer.key"),
    cert: Bun.file("/scratch/peer.pem"),
  },
  async fetch(request) {
    const url = new URL(request.url);
    const st = readState();
    if (url.pathname === "/health") return new Response("ok");

    if (url.pathname === "/client/v4/user/tokens/verify") {
      const mode = st.verifyMode ?? "valid";
      if (mode === "unreachable") return Response.json({ success: false }, { status: 503 });
      if (mode === "invalid") return Response.json({ success: false }, { status: 401 });
      return Response.json({ success: true, result: { status: "active" } });
    }

    const zoneMatch = url.pathname.match(/^\/client\/v4\/zones\/([^/]+)$/);
    if (zoneMatch) {
      if (st.zoneReject) return Response.json({ success: false }, { status: 403 });
      return Response.json({ success: true, result: { id: zoneMatch[1], name: st.zoneName ?? "example.test" } });
    }

    const dnsMatch = url.pathname.match(/^\/client\/v4\/zones\/([^/]+)\/dns_records$/);
    if (dnsMatch) {
      const name = url.searchParams.get("name") ?? "";
      const records = st.dnsRecords?.[name] ?? [];
      return Response.json({ success: true, result: records });
    }

    const tunMatch = url.pathname.match(/^\/client\/v4\/accounts\/([^/]+)\/cfd_tunnel$/);
    if (tunMatch) {
      const name = url.searchParams.get("name") ?? "";
      const all = st.tunnels ?? [];
      const matching = all.filter((t) => t.name === name || t.anyName);
      return Response.json({ success: true, result: matching });
    }

    return Response.json({ success: false, errors: [{ message: "unknown route" }] }, { status: 404 });
  },
});
